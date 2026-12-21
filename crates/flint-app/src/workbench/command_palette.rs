//! 命令面板（`Cmd/Ctrl+Shift+P`）：顶部居中浮层，模糊检索现有动作并执行。
//!
//! 命令来源是本模块的静态注册表 [`COMMANDS`]：每条命令只登记名称、
//! 分类、检索关键词、快捷键标注与可用条件，执行时由工作台把
//! [`CommandId`] 映射回既有 GPUI action 并经 `Window::dispatch_action`
//! 派发，与菜单、快捷键走同一条分发路径，不维护第二套处理逻辑。
//! 主题与界面语言没有既有 action，由工作台直接应用并持久化
//! （与设置模态窗同一份 `settings.json`）。
//!
//! 检索复用 Quick Open 的 `state::fuzzy_score`，对中英文标题、分类与
//! 关键词分别打分取最高；关键词包含英文同义词与中文标题的拼音首字母，
//! 因此中文界面下输入拼音首字母也能命中。空查询时最近使用的命令
//! 置顶（本地记录，上限 [`RECENT_LIMIT`] 条）；不可用命令（如无仓库
//! 时的 Git 动作）置灰并说明原因，键盘导航跳过、回车与点击不执行。

use crate::i18n::tr;
use crate::platform::shortcut_label;
use crate::state::fuzzy_score;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

/// 最近使用命令的记录上限。再多置顶区会挤掉注册表本身的顺序，
/// 用户扫读成本反而上升。
const RECENT_LIMIT: usize = 8;

/// 命令标识。工作台按此映射到既有 action（或主题 / 语言的直接应用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    NewWindow,
    OpenRepo,
    SaveFile,
    CloseTab,
    QuickOpen,
    RecentFiles,
    FindInFiles,
    FindInFile,
    ReplaceInFile,
    ReplaceInFiles,
    GotoDefinition,
    SelectOpenedFile,
    SelectNextOccurrence,
    NextTab,
    PrevTab,
    ToggleMarkdownPreview,
    ToggleDiffMode,
    NextHunk,
    PrevHunk,
    ToggleStageHunk,
    RollbackHunk,
    ToggleBlame,
    OpenFileHistory,
    OpenGitGraph,
    ToggleBottomBar,
    ToggleTerminal,
    ToggleToolWindows,
    ShowFilesPanel,
    ShowChangesPanel,
    ShowStashPanel,
    ShowGitLog,
    ZoomInFont,
    ZoomOutFont,
    ThemeSystem,
    ThemeDark,
    ThemeLight,
    LanguageEnglish,
    LanguageChinese,
    OpenSettings,
    RefreshStatus,
    Commit,
    CommitAndPush,
    ToggleAmend,
    Fetch,
    Pull,
    OpenPushDialog,
    OpenBranchPopover,
    OpenTagDialog,
    CreateStash,
    OpenMergeResolver,
    ContinueOperation,
    AbortOperation,
    StageSelectedLines,
    UnstageSelectedLines,
    DiscardSelectedLines,
    UndoDiscard,
    MinimizeWindow,
    ZoomWindow,
    ToggleFullscreen,
    CycleWindows,
    HideApp,
    HideOtherApps,
    ShowAllApps,
    ShowAbout,
    QuitApp,
}

/// 快捷键标注。`Primary` 按平台拼主修饰键（macOS `⌘`、其它
/// `Ctrl+`），与 `main.rs` 键位表对应；无主修饰键的组合用
/// `Literal` 原样显示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Primary {
        shift: bool,
        alt: bool,
        key: &'static str,
    },
    Literal(&'static str),
}

const fn p(key: &'static str) -> Shortcut {
    Shortcut::Primary {
        shift: false,
        alt: false,
        key,
    }
}

const fn ps(key: &'static str) -> Shortcut {
    Shortcut::Primary {
        shift: true,
        alt: false,
        key,
    }
}

const fn pa(key: &'static str) -> Shortcut {
    Shortcut::Primary {
        shift: false,
        alt: true,
        key,
    }
}

const fn psa(key: &'static str) -> Shortcut {
    Shortcut::Primary {
        shift: true,
        alt: true,
        key,
    }
}

const fn cycle_windows_shortcut() -> Option<Shortcut> {
    // Linux 上 Ctrl+` 归内置终端，循环切换窗口无绑定。
    if cfg!(target_os = "macos") {
        Some(p("`"))
    } else {
        None
    }
}

const fn fullscreen_shortcut() -> Shortcut {
    if cfg!(target_os = "macos") {
        Shortcut::Literal("⌃⌘F")
    } else {
        Shortcut::Literal("F11")
    }
}

impl Shortcut {
    /// 显示文案，与菜单 / Tooltip 的快捷键拼法一致。
    pub fn label(self) -> String {
        match self {
            Shortcut::Primary { shift, alt, key } => shortcut_label(shift, alt, key),
            Shortcut::Literal(text) => text.to_string(),
        }
    }
}

/// 一条命令的注册信息。`slug` 是最近使用记录落盘用的稳定标识，
/// 改名会让旧记录失效（解析时未知 slug 直接丢弃，不报错）。
pub struct CommandSpec {
    pub id: CommandId,
    pub slug: &'static str,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub category_en: &'static str,
    pub category_zh: &'static str,
    /// 检索关键词：英文同义词 + 中文标题拼音首字母（空格分隔）。
    pub keywords: &'static str,
    pub shortcut: Option<Shortcut>,
    /// 需要已打开 Git 仓库才可用；无仓库时置灰并说明原因。
    pub requires_repo: bool,
}

impl CommandSpec {
    pub fn title(&self) -> &'static str {
        tr(self.title_en, self.title_zh)
    }

    pub fn category(&self) -> &'static str {
        tr(self.category_en, self.category_zh)
    }

    /// 对查询的模糊分数：标题（中英）、分类（中英）与关键词分别
    /// 打分取最高，避免长关键词串把标题命中的分数拖低。
    fn score(&self, query: &str) -> Option<i32> {
        let base = [
            self.title_en,
            self.title_zh,
            self.category_en,
            self.category_zh,
            self.keywords,
        ]
        .into_iter()
        .filter_map(|field| fuzzy_score(query, field))
        .max()?;
        // 精确命中优先于打散的子序列命中：查询整词等于某个关键词
        // （含拼音首字母，如 bc 之于保存）或为标题子串时加权，
        // 避免无关命令靠字母打散命中排到前面。
        let query_lower = query.to_lowercase();
        let mut score = base;
        if self
            .keywords
            .split_whitespace()
            .any(|token| token == query_lower)
        {
            score += 50;
        }
        if self.title_en.to_lowercase().contains(&query_lower)
            || self.title_zh.to_lowercase().contains(&query_lower)
        {
            score += 40;
        }
        Some(score)
    }
}

macro_rules! cmd {
    ($id:ident, $slug:literal, $en:literal, $zh:literal,
     $cat_en:literal, $cat_zh:literal, $kw:literal, $shortcut:expr, $repo:expr) => {
        CommandSpec {
            id: CommandId::$id,
            slug: $slug,
            title_en: $en,
            title_zh: $zh,
            category_en: $cat_en,
            category_zh: $cat_zh,
            keywords: $kw,
            shortcut: $shortcut,
            requires_repo: $repo,
        }
    };
}

/// 命令注册表。顺序即空查询（无最近记录）时的展示顺序：
/// 文件、编辑、视图、外观、Git、窗口、应用。
pub const COMMANDS: &[CommandSpec] = &[
    // ---- 文件 ----
    cmd!(
        NewWindow,
        "file.new-window",
        "New Window",
        "新建窗口",
        "File",
        "文件",
        "new window xjck xinjian chuangkou",
        Some(p("N")),
        false
    ),
    cmd!(
        OpenRepo,
        "file.open-repository",
        "Open Repository…",
        "打开仓库…",
        "File",
        "文件",
        "open repository folder dkck dakai cangku",
        Some(p("O")),
        false
    ),
    cmd!(
        SaveFile,
        "file.save",
        "Save",
        "保存",
        "File",
        "文件",
        "save bc baocun",
        Some(p("S")),
        false
    ),
    cmd!(
        CloseTab,
        "file.close-tab",
        "Close Tab",
        "关闭 Tab",
        "File",
        "文件",
        "close tab gb guanbi",
        Some(p("W")),
        false
    ),
    cmd!(
        QuickOpen,
        "file.quick-open",
        "Quick Open…",
        "快速打开…",
        "File",
        "文件",
        "quick open file ksdk kuaisu dakai",
        Some(p("P")),
        false
    ),
    cmd!(
        RecentFiles,
        "file.recent-files",
        "Recent Files…",
        "最近打开的文件…",
        "File",
        "文件",
        "recent files zjdk zuijin dakai wenjian",
        Some(p("E")),
        false
    ),
    cmd!(
        FindInFiles,
        "edit.find-in-files",
        "Find in Files…",
        "在文件中查找…",
        "Edit",
        "编辑",
        "find search grep zwjzcz zai wenjian zhong chazhao",
        Some(ps("F")),
        false
    ),
    cmd!(
        FindInFile,
        "edit.find-in-file",
        "Find in File…",
        "文件内查找…",
        "Edit",
        "编辑",
        "find search file wjncz wenjian nei chazhao",
        Some(p("F")),
        false
    ),
    cmd!(
        ReplaceInFile,
        "edit.replace-in-file",
        "Replace in File…",
        "文件内替换…",
        "Edit",
        "编辑",
        "replace file wjnth wenjian nei tihuan",
        Some(pa("F")),
        false
    ),
    cmd!(
        ReplaceInFiles,
        "edit.replace-in-files",
        "Replace in Files…",
        "在文件中替换…",
        "Edit",
        "编辑",
        "replace search files zwjth zai wenjian zhong tihuan",
        None,
        false
    ),
    cmd!(
        GotoDefinition,
        "edit.go-to-definition",
        "Go to Definition",
        "跳转到定义",
        "Edit",
        "编辑",
        "go to definition tzd dy tiaozhuan dingyi",
        Some(Shortcut::Literal("F12")),
        true
    ),
    cmd!(
        SelectOpenedFile,
        "view.select-opened-file",
        "Select Opened File",
        "定位当前文件",
        "View",
        "视图",
        "select opened file locate reveal tree dwdqwj dingwei dangqian wenjian",
        Some(Shortcut::Literal("⌥F1, 1")),
        false
    ),
    // ---- 视图 ----
    cmd!(
        SelectNextOccurrence,
        "edit.select-next-occurrence",
        "Select Next Occurrence",
        "选中下一个相同词",
        "Edit",
        "编辑",
        "multi cursor select next occurrence word dg b xzxygxtc duoguangbiao xuanzhong xiayige xiangtong ci",
        Some(p("D")),
        false
    ),
    cmd!(
        NextTab,
        "view.next-tab",
        "Next Tab",
        "下一个 Tab",
        "View",
        "视图",
        "next tab xyg xiayige",
        Some(ps("]")),
        false
    ),
    cmd!(
        PrevTab,
        "view.previous-tab",
        "Previous Tab",
        "上一个 Tab",
        "View",
        "视图",
        "previous tab syg shangyige",
        Some(ps("[")),
        false
    ),
    cmd!(
        ToggleMarkdownPreview,
        "view.markdown-preview",
        "Toggle Markdown Preview",
        "Markdown 预览切换",
        "View",
        "视图",
        "markdown preview yl yulan qiehuan",
        Some(ps("V")),
        false
    ),
    cmd!(
        ToggleDiffMode,
        "view.diff-mode",
        "Toggle Side-by-Side/Unified",
        "切换并排/统一视图",
        "View",
        "视图",
        "diff side by side unified qhbpty qiehuan bingpai tongyi",
        Some(ps("D")),
        false
    ),
    cmd!(
        NextHunk,
        "view.next-hunk",
        "Next Hunk",
        "下一个 Hunk",
        "View",
        "视图",
        "next hunk xyg xiayige",
        Some(Shortcut::Literal("F7")),
        true
    ),
    cmd!(
        PrevHunk,
        "view.previous-hunk",
        "Previous Hunk",
        "上一个 Hunk",
        "View",
        "视图",
        "previous hunk syg shangyige",
        Some(Shortcut::Literal("Shift+F7")),
        true
    ),
    cmd!(
        ToggleStageHunk,
        "git.stage-hunk",
        "Stage/Unstage Hunk",
        "暂存/取消暂存 Hunk",
        "Git",
        "Git",
        "stage unstage hunk zc zancun quxiao",
        Some(Shortcut::Literal("Alt+Enter")),
        true
    ),
    cmd!(
        RollbackHunk,
        "git.discard-hunk",
        "Discard Hunk",
        "回滚 Hunk",
        "Git",
        "Git",
        "discard rollback hunk hg huigun",
        Some(Shortcut::Literal("Shift+Alt+Backspace")),
        true
    ),
    cmd!(
        ToggleBlame,
        "view.blame",
        "Annotate (Blame)",
        "Blame 标注",
        "View",
        "视图",
        "annotate blame gutter annotation bz biaozhu",
        Some(ps("B")),
        true
    ),
    cmd!(
        OpenFileHistory,
        "view.file-history",
        "File History",
        "文件历史",
        "View",
        "视图",
        "file history wjls wenjian lishi",
        Some(ps("H")),
        true
    ),
    cmd!(
        OpenGitGraph,
        "view.commit-graph",
        "Commit Graph",
        "提交拓扑图",
        "View",
        "视图",
        "commit graph log tjtp tijiao tuopu",
        Some(ps("G")),
        true
    ),
    cmd!(
        ToggleBottomBar,
        "view.git-log",
        "Show/Hide Git Log",
        "显示/隐藏 Git 日志",
        "View",
        "视图",
        "git log bottom panel xsyc xianshi yincang rizhi",
        Some(p("J")),
        true
    ),
    cmd!(
        ToggleTerminal,
        "view.terminal",
        "Toggle Terminal",
        "显示/隐藏终端",
        "View",
        "视图",
        "terminal shell console zd dk xsyc zhongduan",
        Some(Shortcut::Literal("Ctrl+`")),
        false
    ),
    cmd!(
        ToggleToolWindows,
        "view.tool-windows",
        "Hide/Restore All Tool Windows",
        "隐藏/恢复全部工具栏",
        "View",
        "视图",
        "tool windows sidebar ychf yincang huifu gongju",
        Some(ps("F12")),
        false
    ),
    cmd!(
        ShowFilesPanel,
        "view.files-panel",
        "Files Panel",
        "文件面板",
        "View",
        "视图",
        "files panel tree wjmb wenjian mianban",
        Some(p("1")),
        false
    ),
    cmd!(
        ShowChangesPanel,
        "view.changes-panel",
        "Changes Panel",
        "变更面板",
        "View",
        "视图",
        "changes panel bgmb biangeng mianban",
        Some(p("0")),
        true
    ),
    cmd!(
        ShowStashPanel,
        "view.stash-panel",
        "Stash Panel",
        "Stash 面板",
        "View",
        "视图",
        "stash panel mb mianban",
        Some(p("2")),
        true
    ),
    cmd!(
        ShowGitLog,
        "view.show-git-log",
        "Git Log",
        "Git 日志",
        "View",
        "视图",
        "git log history rz rizhi",
        Some(p("9")),
        true
    ),
    cmd!(
        ZoomInFont,
        "view.zoom-in-font",
        "Increase Editor Font Size",
        "放大编辑器字号",
        "View",
        "视图",
        "zoom in font bigger fdzh fangda zihao",
        Some(p("=")),
        false
    ),
    cmd!(
        ZoomOutFont,
        "view.zoom-out-font",
        "Decrease Editor Font Size",
        "缩小编辑器字号",
        "View",
        "视图",
        "zoom out font smaller sxzh suoxiao zihao",
        Some(p("-")),
        false
    ),
    // ---- 外观 ----
    cmd!(
        ThemeSystem,
        "appearance.theme-system",
        "Theme: System",
        "主题：跟随系统",
        "Appearance",
        "外观",
        "theme system appearance zt gsxt zhuti gensui xitong",
        None,
        false
    ),
    cmd!(
        ThemeDark,
        "appearance.theme-dark",
        "Theme: Dark",
        "主题：深色",
        "Appearance",
        "外观",
        "theme dark appearance zt ss zhuti shense",
        None,
        false
    ),
    cmd!(
        ThemeLight,
        "appearance.theme-light",
        "Theme: Light",
        "主题：浅色",
        "Appearance",
        "外观",
        "theme light appearance zt qs zhuti qianse",
        None,
        false
    ),
    cmd!(
        LanguageEnglish,
        "appearance.language-english",
        "Language: English",
        "界面语言：English",
        "Appearance",
        "外观",
        "language english locale jmyy jiemian yuyan",
        None,
        false
    ),
    cmd!(
        LanguageChinese,
        "appearance.language-chinese",
        "Language: 简体中文",
        "界面语言：简体中文",
        "Appearance",
        "外观",
        "language chinese locale jmyy jtzw jiemian yuyan jianti zhongwen",
        None,
        false
    ),
    cmd!(
        OpenSettings,
        "app.settings",
        "Settings…",
        "设置…",
        "App",
        "应用",
        "settings preferences sz shezhi",
        Some(p(",")),
        false
    ),
    // ---- Git ----
    cmd!(
        RefreshStatus,
        "git.refresh-status",
        "Refresh Status",
        "刷新状态",
        "Git",
        "Git",
        "refresh status sxzt shuaxin zhuangtai",
        Some(p("R")),
        true
    ),
    cmd!(
        Commit,
        "git.commit",
        "Commit",
        "提交",
        "Git",
        "Git",
        "commit tj tijiao",
        Some(p("K")),
        true
    ),
    cmd!(
        CommitAndPush,
        "git.commit-and-push",
        "Commit and Push",
        "提交并推送",
        "Git",
        "Git",
        "commit and push tjbts tijiao bing tuisong",
        Some(pa("K")),
        true
    ),
    cmd!(
        ToggleAmend,
        "git.toggle-amend",
        "Toggle Amend",
        "切换 Amend",
        "Git",
        "Git",
        "amend qh qiehuan",
        Some(pa("M")),
        true
    ),
    cmd!(
        Fetch,
        "git.fetch",
        "Fetch",
        "Fetch",
        "Git",
        "Git",
        "fetch hq huoqu",
        Some(psa("F")),
        true
    ),
    cmd!(
        Pull,
        "git.pull",
        "Pull",
        "Pull",
        "Git",
        "Git",
        "pull lq laqu update",
        Some(p("T")),
        true
    ),
    cmd!(
        OpenPushDialog,
        "git.push",
        "Push…",
        "推送…",
        "Git",
        "Git",
        "push ts tuisong",
        Some(ps("K")),
        true
    ),
    cmd!(
        OpenBranchPopover,
        "git.branches",
        "Branches…",
        "分支…",
        "Git",
        "Git",
        "branch checkout switch fz fenzhi qiehuan",
        Some(p("B")),
        true
    ),
    cmd!(
        OpenTagDialog,
        "git.tags",
        "Tags…",
        "标签…",
        "Git",
        "Git",
        "tag bq biaoqian",
        None,
        true
    ),
    cmd!(
        CreateStash,
        "git.create-stash",
        "Create Stash…",
        "创建 Stash…",
        "Git",
        "Git",
        "create stash cj chuangjian",
        Some(psa("S")),
        true
    ),
    cmd!(
        OpenMergeResolver,
        "git.resolve-conflicts",
        "Resolve Conflicts…",
        "解决冲突…",
        "Git",
        "Git",
        "merge conflict resolve jjct jiejue chongtu",
        Some(ps("M")),
        true
    ),
    cmd!(
        ContinueOperation,
        "git.continue-operation",
        "Continue Operation",
        "继续当前操作",
        "Git",
        "Git",
        "continue operation rebase cherry-pick jxcz jixu caozuo",
        Some(pa("Enter")),
        true
    ),
    cmd!(
        AbortOperation,
        "git.abort-operation",
        "Abort Operation",
        "中止当前操作",
        "Git",
        "Git",
        "abort operation zzcz zhongzhi caozuo",
        None,
        true
    ),
    cmd!(
        StageSelectedLines,
        "git.stage-selected-lines",
        "Stage Selected Lines",
        "暂存选中行",
        "Git",
        "Git",
        "stage selected lines zcxzh zancun xuanzhong hang",
        None,
        true
    ),
    cmd!(
        UnstageSelectedLines,
        "git.unstage-selected-lines",
        "Unstage Selected Lines",
        "取消暂存选中行",
        "Git",
        "Git",
        "unstage selected lines qxzcxzh quxiao zancun xuanzhong hang",
        None,
        true
    ),
    cmd!(
        DiscardSelectedLines,
        "git.discard-selected-lines",
        "Discard Selected Lines",
        "回滚选中行",
        "Git",
        "Git",
        "discard selected lines hgxzh huigun xuanzhong hang",
        None,
        true
    ),
    cmd!(
        UndoDiscard,
        "git.undo-discard",
        "Undo Discard",
        "撤销回滚",
        "Git",
        "Git",
        "undo discard cxhg chexiao huigun",
        Some(pa("Z")),
        true
    ),
    // ---- 窗口 / 应用 ----
    cmd!(
        MinimizeWindow,
        "window.minimize",
        "Minimize",
        "最小化",
        "Window",
        "窗口",
        "minimize window zxh zuixiaohua",
        Some(p("M")),
        false
    ),
    cmd!(
        ZoomWindow,
        "window.zoom",
        "Zoom",
        "缩放",
        "Window",
        "窗口",
        "zoom window sf suofang",
        None,
        false
    ),
    cmd!(
        ToggleFullscreen,
        "window.fullscreen",
        "Toggle Full Screen",
        "切换全屏",
        "Window",
        "窗口",
        "full screen fullscreen qp quanping",
        Some(fullscreen_shortcut()),
        false
    ),
    cmd!(
        CycleWindows,
        "window.cycle",
        "Cycle Windows",
        "循环切换窗口",
        "Window",
        "窗口",
        "cycle windows switch xhqh xunhuan qiehuan chuangkou",
        cycle_windows_shortcut(),
        false
    ),
    cmd!(
        HideApp,
        "app.hide",
        "Hide FlintEdit",
        "隐藏 FlintEdit",
        "App",
        "应用",
        "hide app yc yincang",
        Some(p("H")),
        false
    ),
    cmd!(
        HideOtherApps,
        "app.hide-others",
        "Hide Others",
        "隐藏其他应用",
        "App",
        "应用",
        "hide others ycqtyy yincang qita yingyong",
        Some(pa("H")),
        false
    ),
    cmd!(
        ShowAllApps,
        "app.show-all",
        "Show All",
        "显示全部",
        "App",
        "应用",
        "show all xsqb xianshi quanbu",
        None,
        false
    ),
    cmd!(
        ShowAbout,
        "app.about",
        "About FlintEdit",
        "关于 FlintEdit",
        "App",
        "应用",
        "about version gy guanyu banben",
        None,
        false
    ),
    cmd!(
        QuitApp,
        "app.quit",
        "Quit FlintEdit",
        "退出 FlintEdit",
        "App",
        "应用",
        "quit exit tc tuichu",
        Some(p("Q")),
        false
    ),
];

/// 按标识查注册信息。注册表与 [`CommandId`] 一一对应，查不到
/// 说明两处漂移，返回 `None` 由调用方兜底而不是 panic。
pub fn spec(id: CommandId) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.id == id)
}

fn command_by_slug(slug: &str) -> Option<CommandId> {
    COMMANDS.iter().find(|spec| spec.slug == slug).map(|s| s.id)
}

/// 排序后的一行：命令、是否可用、是否来自最近使用置顶。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankedCommand {
    pub id: CommandId,
    pub enabled: bool,
    pub recent: bool,
}

/// 命令排序（纯函数，单测覆盖）。
///
/// 空查询：最近使用的命令按记录顺序置顶，其余按注册表顺序，
/// 不重复。非空查询：模糊分数降序，同分按注册表顺序保证稳定。
/// `has_repo` 为假时需要仓库的命令标记为不可用但不隐藏。
pub fn rank_commands(query: &str, has_repo: bool, recent: &[CommandId]) -> Vec<RankedCommand> {
    let enabled = |spec: &CommandSpec| has_repo || !spec.requires_repo;
    let query = query.trim();
    if query.is_empty() {
        let mut out: Vec<RankedCommand> = Vec::with_capacity(COMMANDS.len());
        for id in recent.iter().take(RECENT_LIMIT) {
            if let Some(spec) = spec(*id) {
                if !out.iter().any(|row| row.id == *id) {
                    out.push(RankedCommand {
                        id: *id,
                        enabled: enabled(spec),
                        recent: true,
                    });
                }
            }
        }
        for spec in COMMANDS {
            if !out.iter().any(|row| row.id == spec.id) {
                out.push(RankedCommand {
                    id: spec.id,
                    enabled: enabled(spec),
                    recent: false,
                });
            }
        }
        return out;
    }
    let mut scored: Vec<(usize, i32, &CommandSpec)> = COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(index, spec)| spec.score(query).map(|score| (index, score, spec)))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
        .into_iter()
        .map(|(_, _, spec)| RankedCommand {
            id: spec.id,
            enabled: enabled(spec),
            recent: false,
        })
        .collect()
}

/// 把一次执行记入最近列表：已存在的移到最前，超上限截断。
pub fn record_recent(recent: &mut Vec<CommandId>, id: CommandId) {
    recent.retain(|existing| *existing != id);
    recent.insert(0, id);
    recent.truncate(RECENT_LIMIT);
}

/// 解析最近记录文件（slug 字符串数组）。损坏或未知 slug 一律
/// 丢弃，绝不让一份坏记录挡住命令面板打开。
pub fn parse_recent(text: &str) -> Vec<CommandId> {
    let Ok(slugs) = serde_json::from_str::<Vec<String>>(text) else {
        return Vec::new();
    };
    let mut out: Vec<CommandId> = Vec::new();
    for slug in slugs {
        if let Some(id) = command_by_slug(&slug) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        if out.len() >= RECENT_LIMIT {
            break;
        }
    }
    out
}

fn recent_path() -> std::path::PathBuf {
    crate::ui_kit::app_data_dir().join("command-palette-recent.json")
}

fn load_recent() -> Vec<CommandId> {
    std::fs::read_to_string(recent_path())
        .map(|text| parse_recent(&text))
        .unwrap_or_default()
}

fn save_recent(recent: &[CommandId]) {
    let slugs: Vec<&str> = recent
        .iter()
        .filter_map(|id| spec(*id).map(|spec| spec.slug))
        .collect();
    let Ok(text) = serde_json::to_string(&slugs) else {
        return;
    };
    let path = recent_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 最近记录丢了只是下次不置顶，不值得为此弹错或做原子写。
    let _ = std::fs::write(path, text);
}

/// 命令面板向工作台发出的事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPaletteEvent {
    /// 执行一条命令。关闭与焦点恢复由工作台在派发前完成。
    Execute(CommandId),
    Dismiss,
}

impl EventEmitter<CommandPaletteEvent> for CommandPalette {}

/// 命令面板状态。与 Quick Open 同构：输入框 + 列表 + 焦点往返。
pub struct CommandPalette {
    pub query: String,
    /// 当前高亮行在 `ranked` 里的下标（始终落在可用行上，
    /// 除非全部不可用）。
    pub active: usize,
    pub ranked: Vec<RankedCommand>,
    pub open: bool,
    has_repo: bool,
    recent: Vec<CommandId>,
    recent_loaded: bool,
    input: Option<Entity<InputState>>,
    overlay_focus: OverlayFocus,
    scroll_handle: ScrollHandle,
}

impl CommandPalette {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            active: 0,
            ranked: Vec::new(),
            open: false,
            has_repo: false,
            recent: Vec::new(),
            recent_loaded: false,
            input: None,
            overlay_focus: OverlayFocus::new(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Type a command name…", "输入命令名称…"))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let query = state.read(cx).value().to_string();
                this.set_query(query);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(id) = this.take_accept() {
                    cx.emit(CommandPaletteEvent::Execute(id));
                }
            }
            _ => {}
        })
        .detach();

        let mut this = Self::new();
        this.input = Some(input);
        this
    }

    /// 打开面板。`has_repo` 决定 Git 类命令是否可用。
    pub fn show(&mut self, has_repo: bool) {
        if !self.recent_loaded {
            self.recent = load_recent();
            self.recent_loaded = true;
        }
        self.has_repo = has_repo;
        self.query.clear();
        self.open = true;
        self.recompute();
    }

    /// 在真窗口里打开并清空、聚焦输入框。
    pub fn show_and_focus(&mut self, has_repo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay_focus.capture_from(window, &*cx);
        self.show(has_repo);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.query.clear();
        self.ranked.clear();
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.recompute();
    }

    fn recompute(&mut self) {
        self.ranked = rank_commands(&self.query, self.has_repo, &self.recent);
        self.active = self.ranked.iter().position(|row| row.enabled).unwrap_or(0);
    }

    /// 下移高亮，跳过不可用行并回绕。
    pub fn move_down(&mut self) {
        self.step(1);
    }

    /// 上移高亮，跳过不可用行并回绕。
    pub fn move_up(&mut self) {
        self.step(-1);
    }

    fn step(&mut self, delta: isize) {
        let len = self.ranked.len();
        if len == 0 || !self.ranked.iter().any(|row| row.enabled) {
            return;
        }
        let mut next = self.active as isize;
        loop {
            next = (next + delta).rem_euclid(len as isize);
            if self.ranked[next as usize].enabled {
                break;
            }
        }
        self.active = next as usize;
        self.scroll_handle.scroll_to_item(self.active);
    }

    /// 回车确认：返回高亮命令；高亮行不可用或无结果时为 `None`。
    pub fn accept(&self) -> Option<CommandId> {
        self.ranked
            .get(self.active)
            .filter(|row| row.enabled)
            .map(|row| row.id)
    }

    /// 一次性取走回车确认结果并关闭面板。
    ///
    /// Input 的 `PressEnter`（异步 effect）与卡片 `on_key_down`
    /// （同步冒泡）是两条独立回车路径，同一次按键都会触达；
    /// 先到者 hide 清空 `ranked`，后到者 `accept` 返回 `None`，
    /// 保证命令只执行一次（与 Quick Open 等同构浮层一致）。
    pub fn take_accept(&mut self) -> Option<CommandId> {
        let id = self.accept()?;
        self.hide();
        Some(id)
    }

    /// 记一次执行并落盘最近记录（工作台在派发前调用）。
    pub fn note_executed(&mut self, id: CommandId) {
        record_recent(&mut self.recent, id);
        self.recent_loaded = true;
        save_recent(&self.recent);
    }
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        if !self.open {
            return div().into_any_element();
        }

        let mut list = div()
            .id("command-palette-list")
            .flex()
            .flex_col()
            .max_h(px(400.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);

        if self.ranked.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_size(px(theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(tr("No matching commands", "没有匹配的命令")),
            );
        }

        for (i, row) in self.ranked.iter().enumerate() {
            let Some(spec) = spec(row.id) else {
                continue;
            };
            let is_active = i == self.active && row.enabled;
            let category = if row.recent {
                tr("Recent", "最近使用")
            } else {
                spec.category()
            };
            let title_color = if !row.enabled {
                colors.text_muted
            } else if is_active {
                colors.text
            } else {
                colors.text_secondary
            };
            let mut line = shell::list_row(SharedString::from(format!("cp-{i}")), is_active, cx)
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(72.))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(category)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(title_color)
                        .child(SharedString::from(spec.title())),
                );
            if !row.enabled {
                line = line.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("No repository open", "尚未打开仓库")),
                );
            }
            if let Some(shortcut) = spec.shortcut {
                line = line.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(shortcut.label())),
                );
            }
            if row.enabled {
                let id = row.id;
                line = line
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                        if this.active != i {
                            this.active = i;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.hide();
                        cx.emit(CommandPaletteEvent::Execute(id));
                    }));
            }
            list = list.child(motion::selection_transition(
                SharedString::from(format!("cp-{i}")),
                is_active,
                colors.surface_overlay,
                colors.selection_bg,
                line,
            ));
        }

        let mut card = shell::card("command-palette-card", shell::DIALOG_WIDTH, cx)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                }
                match ev.keystroke.key.as_str() {
                    "up" => {
                        this.move_up();
                        cx.notify();
                    }
                    "down" => {
                        this.move_down();
                        cx.notify();
                    }
                    "escape" => {
                        this.hide_and_restore(window, cx);
                        cx.emit(CommandPaletteEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" => {
                        // 仅普通回车执行；带修饰键的回车不触发
                        // （Cmd/Ctrl+Enter 还会经 Input 发 PressEnter）。
                        let m = ev.keystroke.modifiers;
                        if !m.platform && !m.control && !m.alt && !m.shift {
                            if let Some(id) = this.take_accept() {
                                cx.emit(CommandPaletteEvent::Execute(id));
                            }
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .text_size(px(theme::ui_font_size_md()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(SharedString::from(if crate::i18n::is_zh() {
                                format!("命令面板 · {} 条命令", COMMANDS.len())
                            } else {
                                format!("Command Palette · {} commands", COMMANDS.len())
                            })),
                    )
                    .child(
                        FlintButton::new(tr("Esc to close", "Esc 关闭"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id("cp-close")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.hide_and_restore(window, cx);
                                cx.emit(CommandPaletteEvent::Dismiss);
                                cx.notify();
                            })),
                    ),
            );

        if let Some(input) = &self.input {
            card = card.child(Input::new(input));
        }

        card.child(list).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(rows: &[RankedCommand]) -> Vec<CommandId> {
        rows.iter().map(|row| row.id).collect()
    }

    #[test]
    fn registry_slugs_are_unique_and_resolvable() {
        let mut slugs: Vec<&str> = COMMANDS.iter().map(|spec| spec.slug).collect();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), COMMANDS.len(), "slug 必须唯一");
        for spec in COMMANDS {
            assert_eq!(command_by_slug(spec.slug), Some(spec.id));
            assert_eq!(super::spec(spec.id).map(|s| s.slug), Some(spec.slug));
        }
    }

    #[test]
    fn empty_query_lists_all_commands_in_registry_order() {
        let rows = rank_commands("", true, &[]);
        assert_eq!(rows.len(), COMMANDS.len());
        assert_eq!(ids(&rows)[0], CommandId::NewWindow);
        assert!(rows.iter().all(|row| row.enabled && !row.recent));
    }

    #[test]
    fn recent_commands_pin_to_top_on_empty_query() {
        let recent = vec![CommandId::Commit, CommandId::SaveFile];
        let rows = rank_commands("", true, &recent);
        assert_eq!(ids(&rows)[..2], [CommandId::Commit, CommandId::SaveFile]);
        assert!(rows[0].recent && rows[1].recent);
        assert_eq!(rows.len(), COMMANDS.len(), "置顶不得产生重复行");
    }

    #[test]
    fn fuzzy_query_matches_english_title() {
        let rows = rank_commands("push", true, &[]);
        assert!(ids(&rows).contains(&CommandId::OpenPushDialog));
        assert!(ids(&rows).contains(&CommandId::CommitAndPush));
    }

    #[test]
    fn fuzzy_query_matches_chinese_title_and_pinyin_initials() {
        let by_title = rank_commands("保存", true, &[]);
        assert_eq!(ids(&by_title)[0], CommandId::SaveFile);
        let by_pinyin = rank_commands("bc", true, &[]);
        assert_eq!(
            ids(&by_pinyin)[0],
            CommandId::SaveFile,
            "拼音首字母整词命中应排第一"
        );
        let settings = rank_commands("sz", true, &[]);
        assert!(ids(&settings).contains(&CommandId::OpenSettings));
    }

    #[test]
    fn query_matches_category() {
        let rows = rank_commands("appearance", true, &[]);
        let found = ids(&rows);
        assert!(found.contains(&CommandId::ThemeDark));
        assert!(found.contains(&CommandId::LanguageChinese));
    }

    #[test]
    fn no_match_returns_empty() {
        assert!(rank_commands("zzzz-no-match", true, &[]).is_empty());
    }

    #[test]
    fn repo_commands_disabled_without_repository() {
        let rows = rank_commands("", false, &[]);
        let commit = rows.iter().find(|row| row.id == CommandId::Commit).unwrap();
        assert!(!commit.enabled, "无仓库时 Git 命令应置灰而非隐藏");
        let save = rows
            .iter()
            .find(|row| row.id == CommandId::SaveFile)
            .unwrap();
        assert!(save.enabled);
        assert_eq!(rows.len(), COMMANDS.len());
    }

    #[test]
    fn navigation_skips_disabled_rows_and_wraps() {
        let mut palette = CommandPalette::new();
        palette.has_repo = false;
        palette.open = true;
        palette.set_query("git");
        // 查询结果里混有不可用行时，导航只落在可用行上。
        if palette.ranked.iter().any(|row| row.enabled) {
            assert!(palette.ranked[palette.active].enabled);
            for _ in 0..palette.ranked.len() * 2 {
                palette.move_down();
                assert!(palette.ranked[palette.active].enabled);
            }
            for _ in 0..palette.ranked.len() * 2 {
                palette.move_up();
                assert!(palette.ranked[palette.active].enabled);
            }
        }
    }

    #[test]
    fn navigation_wraps_around_enabled_rows() {
        let mut palette = CommandPalette::new();
        palette.recent_loaded = true;
        palette.show(true);
        palette.set_query("theme");
        let count = palette.ranked.len();
        assert!(count >= 3);
        assert_eq!(palette.active, 0);
        palette.move_up();
        assert_eq!(palette.active, count - 1, "上移应回绕到末尾");
        palette.move_down();
        assert_eq!(palette.active, 0, "下移应回绕到开头");
    }

    #[test]
    fn accept_returns_active_enabled_command_only() {
        let mut palette = CommandPalette::new();
        palette.recent_loaded = true;
        palette.show(true);
        palette.set_query("保存");
        assert_eq!(palette.accept(), Some(CommandId::SaveFile));

        palette.set_query("zzzz-no-match");
        assert_eq!(palette.accept(), None);

        // 无仓库时高亮落在首个可用行，回车不会执行置灰命令。
        let mut palette = CommandPalette::new();
        palette.recent_loaded = true;
        palette.show(false);
        assert!(palette.ranked[palette.active].enabled);
        assert!(palette.accept().is_some());
    }

    #[test]
    fn query_change_resets_active_to_first_enabled() {
        let mut palette = CommandPalette::new();
        palette.recent_loaded = true;
        palette.show(true);
        palette.move_down();
        palette.move_down();
        palette.set_query("push");
        assert_eq!(palette.active, 0);
    }

    #[test]
    fn record_recent_moves_to_front_and_caps() {
        let mut recent = vec![CommandId::SaveFile, CommandId::Commit];
        record_recent(&mut recent, CommandId::Commit);
        assert_eq!(recent, vec![CommandId::Commit, CommandId::SaveFile]);
        for spec in COMMANDS.iter().take(RECENT_LIMIT + 4) {
            record_recent(&mut recent, spec.id);
        }
        assert_eq!(recent.len(), RECENT_LIMIT);
    }

    #[test]
    fn parse_recent_drops_unknown_and_broken_records() {
        assert_eq!(
            parse_recent(r#"["git.commit","nope","file.save","git.commit"]"#),
            vec![CommandId::Commit, CommandId::SaveFile]
        );
        assert!(parse_recent("not json").is_empty());
        assert!(parse_recent("{}").is_empty());
    }

    #[test]
    fn take_accept_is_one_shot() {
        let mut palette = CommandPalette::new();
        palette.show(true);
        let first = palette.take_accept();
        assert!(first.is_some());
        // 第二条回车路径（异步 PressEnter）必须拿到 None。
        assert_eq!(palette.take_accept(), None);
        assert!(!palette.open);
    }

    #[test]
    fn hide_clears_state() {
        let mut palette = CommandPalette::new();
        palette.recent_loaded = true;
        palette.show(true);
        palette.set_query("push");
        palette.hide();
        assert!(!palette.open);
        assert!(palette.query.is_empty());
        assert!(palette.ranked.is_empty());
    }
}
