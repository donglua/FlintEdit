//! FlintEdit 图标源（Phase 1，RFC §4.2 / §5）。
//!
//! 用 `gpui_kit::assets::icon_assets!` 按名选取 48 个 Lucide 图标，
//! 与 gpui-kit 默认的 101 个组件图标组合成唯一的 [`AppAssets`]，
//! 在 `main.rs` 里经 `.with_assets(AppAssets)` 注册。
//!
//! ## 体积门禁
//!
//! - 本文件只选 48 个图标；按 gpui-kit 官方实测（Lucide 1.43.0、
//!   Linux x86_64、release、strip），+10 图标约 +19 KiB，47 图标
//!   预计增量约 +80 KiB，**< 100 KB 门禁**（Mac 实测复核，见下）。
//! - **`AllAssets`（1,830 图标，+1.02 MiB）禁用**：本文件不得出现
//!   `AllAssets`；`IconName::ALL` 只用于枚举，不注册为源。
//! - 增量体积的 Mac 实测方法：`cargo build -p flint-app --release`
//!   前后对比 `target/release/flint-app` 大小；本机是 Linux 且无
//!   cargo 工具链，**此处不谎称已测**，待 Mac 验证。
//!
//! ## 命名规则
//!
//! 宏参数是 `IconName` 变体标识符（不是字符串/路径/文件名），
//! 写错或不存在的名字会在编译期失败——这是好事：漏选的图标在
//! Mac 编译时就会暴露，而不是运行时空白。图标名按 Lucide 1.43.0
//! 规范选取；若 gpui-kit-assets 0.13.0 的目录版本有出入，
//! 以 Mac 编译报错为准调整（只改本文件的宏参数一行）。
//!
//! ## 零业务依赖
//!
//! 本模块只依赖 gpui-kit，不 `use` 任何 `flint-core` 或 Git 类型。
//! 图标由谁渲染、点了做什么，是 `workbench/` / `views/` 的事。

use std::borrow::Cow;

use gpui_kit::assets::{icon_assets, Assets as ComponentAssets, IconName};
use gpui_kit::component::Icon;
use gpui_kit::{AssetSource, Result, SharedString};

/// 重导出：`ui_kit` 内部（components 等）经此取图标名，
/// `workbench/` / `views/` 不直接 `use gpui_kit`。
pub use gpui_kit::assets::IconName as FlintIconName;

/// Phase 1 选取的图标数量（退出标准之一：增量 < 100 KB）。
///
/// Phase 3 +3（`ArrowDownToLine` 拉取、`ArrowUpFromLine` 推送、
/// `Ban` 加入 .gitignore），其后 +1（`Ellipsis` 更多菜单），
/// 共 48 个；图标增量仍须在 Mac 上实测复核。
pub const FLINT_ICON_COUNT: usize = 55;

// FlintEdit 额外图标源（48 个 Lucide 图标，编译期选取）。
//
// 选型覆盖工作台的五类用途，全部是通用 UI 语义，不绑定任何业务：
//
// - 文件 / 目录：`File` `Files` `FileText` `FilePlus` `FileCode`
//   `Folder` `FolderOpen` `FolderGit2` `FolderPlus`
// - 查找 / 关闭 / 确认：`Search` `X` `Check` `CheckCheck`
//   `Plus` `Minus` `ChevronDown` `ChevronRight` `ChevronUp`
//   `ChevronLeft` `ChevronsUpDown`
// - 设置与版本控制：`Settings` `GitBranch` `GitMerge`
//   `GitPullRequest` `GitFork` `ClockArrowUp` `Clock`
// - 编辑操作：`Save` `Trash` `Copy` `Undo2` `Redo2` `RefreshCw`
//   `Download` `Upload` `Eye` `EyeOff` `Funnel` `Ban`
//   `ArrowDownToLine` `ArrowUpFromLine`
// - 状态与面板：`CircleDot` `TriangleAlert` `Info` `Terminal`
//   `StickyNote` `PanelLeft` `Ellipsis`
icon_assets!(
    pub FlintIcons,
    [
        File,
        Files,
        FileText,
        FilePlus,
        FileCode,
        Folder,
        FolderOpen,
        FolderGit2,
        FolderPlus,
        Search,
        X,
        Check,
        CheckCheck,
        Plus,
        Minus,
        ChevronDown,
        ChevronRight,
        ChevronUp,
        ChevronLeft,
        ChevronsUpDown,
        ChevronsRight,
        ChevronsLeft,
        Settings,
        GitBranch,
        GitMerge,
        GitPullRequest,
        GitFork,
        ClockArrowUp,
        Clock,
        Save,
        Trash,
        Copy,
        Undo2,
        Redo2,
        RefreshCw,
        Download,
        Upload,
        Eye,
        EyeOff,
        Funnel,
        Ban,
        ArrowDownToLine,
        ArrowUpFromLine,
        CircleDot,
        TriangleAlert,
        Info,
        Terminal,
        StickyNote,
        PanelLeft,
        Ellipsis,
        Crosshair,
        Archive,
        GitCommitHorizontal,
        Sparkles,
        Command,
    ]
);

/// 左栏图标集：24 viewBox、stroke 2、圆角端点，造型高区分度。
/// 覆写同名 Lucide 路径，其余图标仍走 FlintIcons / 组件默认源。
fn custom_icon(path: &str) -> Option<&'static [u8]> {
    macro_rules! svg {
        ($body:literal) => {
            concat!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" ",
                "viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" ",
                "stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
                $body,
                "</svg>"
            )
            .as_bytes()
        };
    }
    Some(match path {
        // file / folder
        "icons/folder.svg" => svg!("<path d=\"M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z\"/>"),
        // branch
        "icons/git-branch.svg" => svg!("<circle cx=\"6\" cy=\"5\" r=\"2.5\"/><circle cx=\"18\" cy=\"5\" r=\"2.5\"/><circle cx=\"6\" cy=\"19\" r=\"2.5\"/><path d=\"M6 7.5v9\"/><path d=\"M18 7.5c0 4.5-3.5 5-7 5.8\"/>"),
        // history
        "icons/clock-arrow-up.svg" => svg!("<path d=\"M3.5 12a8.5 8.5 0 1 0 2.5-6\"/><path d=\"M3 4v5h5\"/><path d=\"M12 8v4.5l3 2\"/>"),
        // search
        "icons/search.svg" => svg!("<circle cx=\"11\" cy=\"11\" r=\"7\"/><path d=\"m16.5 16.5 5 5\"/>"),
        // settings
        "icons/settings.svg" => svg!("<circle cx=\"12\" cy=\"12\" r=\"3.2\"/><path d=\"M12 2.8v3M12 18.2v3M2.8 12h3M18.2 12h3M5.5 5.5l2.1 2.1M16.4 16.4l2.1 2.1M18.5 5.5l-2.1 2.1M7.6 16.4l-2.1 2.1\"/>"),
        // terminal
        "icons/terminal.svg" => svg!("<rect x=\"3\" y=\"5\" width=\"18\" height=\"14\" rx=\"2.5\"/><path d=\"m7 9.5 3 2.5-3 2.5\"/><path d=\"M13 15h4\"/>"),
        // stash: tray with down arrow
        "icons/archive.svg" => svg!("<path d=\"M12 3v9\"/><path d=\"m7.5 8 4.5 4.5L16.5 8\"/><path d=\"M4 13.5 5.8 8.8A2 2 0 0 1 7.7 7.5h.8M20 13.5l-1.8-4.7a2 2 0 0 0-1.9-1.3h-.8\"/><path d=\"M4 13.5h5a3 3 0 0 0 6 0h5v4A2.5 2.5 0 0 1 17.5 20h-11A2.5 2.5 0 0 1 4 17.5Z\"/>"),
        // commit: horizontal line with filled node
        "icons/git-commit-horizontal.svg" => svg!("<path d=\"M3 12h5M16 12h5\"/><circle cx=\"12\" cy=\"12\" r=\"3.5\" fill=\"currentColor\" stroke=\"none\"/>"),
        // ai: four-point sparkle
        "icons/sparkles.svg" => svg!("<path d=\"M12 3c.8 4.8 2.7 7.2 8 9-5.3 1.8-7.2 4.2-8 9-.8-4.8-2.7-7.2-8-9 5.3-1.8 7.2-4.2 8-9Z\"/>"),
        // command palette
        "icons/command.svg" => svg!("<rect x=\"3\" y=\"5\" width=\"18\" height=\"14\" rx=\"2.5\"/><path d=\"m7 9.5 2.5 2L7 13.5\"/><path d=\"M12.5 9.5H17M12.5 13H17M7 16.5h7\"/>"),
        _ => return None,
    })
}

/// 应用唯一的资源源：先查 `FlintIcons`，再回落到默认组件图标。
///
/// 顺序不能反：原生 `ComponentAssets.load` 对未知路径直接返回错误，
/// 先查它会堵死回落（见 gpui-kit 官方文档「Start with the default
/// source」一节）。`list` 合并、排序、去重，让调用方看到的键集合
/// 与 `load` 能服务的一致。
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = custom_icon(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = FlintIcons.load(path)? {
            return Ok(Some(bytes));
        }

        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ComponentAssets.list(path)?;

        paths.extend(FlintIcons.list(path)?);

        paths.sort();
        paths.dedup();

        Ok(paths)
    }
}

/// 统一图标封装：业务代码只调 `icon(IconName::Search)`，不直接
/// 拼 `Icon::new(...)`，也不关心图标来自默认源还是 `FlintIcons`。
///
/// 渲染尺寸走 gpui-kit `Icon` 的默认值；需要固定尺寸时由调用方
/// 在外层 `div` 上约束（`Icon` 本身不暴露与主题无关的尺寸参数）。
/// 在需要实体（`Entity`）的场合用 `icon(name).view(cx)`。
pub fn icon(name: IconName) -> Icon {
    Icon::new(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flint_icons_declares_55_icons() {
        let listed = FlintIcons.list("icons/").expect("FlintIcons.list 应成功");
        assert_eq!(
            listed.len(),
            FLINT_ICON_COUNT,
            "FlintIcons 应恰好声明 55 个图标，当前 {} 个",
            listed.len()
        );
        // 每个声明的图标都必须能按路径取到字节。
        for name in [
            IconName::File,
            IconName::FolderGit2,
            IconName::GitPullRequest,
            IconName::TriangleAlert,
            IconName::PanelLeft,
            IconName::Ban,
            IconName::ArrowDownToLine,
            IconName::ArrowUpFromLine,
            IconName::Crosshair,
        ] {
            let path = name.path();
            let bytes = FlintIcons
                .load(&path)
                .expect("FlintIcons.load 应成功")
                .unwrap_or_else(|| panic!("{path} 应在 FlintIcons 中"));
            assert!(!bytes.is_empty(), "{path} 的 SVG 不应为空");
        }
    }

    #[test]
    fn flint_icons_does_not_load_unselected_icons() {
        // `Rocket` 是 Lucide 目录里真实存在、但 Phase 1 未选的图标：
        // 未选 = 不嵌入 = `Ok(None)`，而不是静默回落到别的图。
        let missing = FlintIcons
            .load("icons/rocket.svg")
            .expect("FlintIcons.load 应成功");
        assert!(missing.is_none(), "未选图标不应被 FlintIcons 服务");
    }

    #[test]
    fn app_assets_serves_extra_and_default_icons() {
        let assets = AppAssets;
        // 额外图标（FlintIcons）与默认组件图标（Assets）都能取到。
        assert!(
            assets
                .load("icons/search.svg")
                .expect("AppAssets.load 应成功")
                .is_some(),
            "额外图标 search 应可取"
        );
        assert!(
            assets
                .load("icons/inbox.svg")
                .expect("AppAssets.load 应成功")
                .is_some(),
            "默认组件图标 inbox 应可取"
        );
        let listed = assets.list("icons/").expect("AppAssets.list 应成功");
        assert!(listed.iter().any(|p| &**p == "icons/search.svg"));
        assert!(listed.iter().any(|p| &**p == "icons/inbox.svg"));
        // 合并后去重：55 个额外图标可能与默认 101 部分重叠（如 Search），
        // 因此只断言下界（≥ 默认 101）与上界（≤ 101 + 55），不写死总数；
        // 但 55 个额外路径必须全部在列。
        assert!(listed.len() >= 101, "合并列表不应少于默认 101 个");
        assert!(listed.len() <= 101 + FLINT_ICON_COUNT);
        for path in FlintIcons.list("icons/").expect("FlintIcons.list 应成功") {
            assert!(listed.contains(&path), "合并列表应包含额外图标 {path}");
        }
    }

    #[test]
    fn custom_rail_icons_override_lucide_paths() {
        for path in [
            "icons/folder.svg",
            "icons/git-branch.svg",
            "icons/clock-arrow-up.svg",
            "icons/search.svg",
            "icons/settings.svg",
            "icons/terminal.svg",
            "icons/archive.svg",
            "icons/git-commit-horizontal.svg",
            "icons/sparkles.svg",
            "icons/command.svg",
        ] {
            let bytes = AppAssets
                .load(path)
                .expect("AppAssets.load 应成功")
                .unwrap_or_else(|| panic!("{path} 应可取"));
            let text = std::str::from_utf8(&bytes).expect("SVG 应为 UTF-8");
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{path}");
            assert!(text.contains("stroke-width=\"2\""), "{path}");
            assert_eq!(&*bytes, custom_icon(path).expect("custom"), "{path}");
        }
    }

    #[test]
    fn icon_wrapper_constructs_without_app() {
        // 统一封装只是构造元素，不需要 App 上下文。
        let _ = icon(IconName::Search);
        let _ = icon(IconName::GitBranch);
    }
}
