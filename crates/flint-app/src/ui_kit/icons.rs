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
pub const FLINT_ICON_COUNT: usize = 49;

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
    ]
);

/// 应用唯一的资源源：先查 `FlintIcons`，再回落到默认组件图标。
///
/// 顺序不能反：原生 `ComponentAssets.load` 对未知路径直接返回错误，
/// 先查它会堵死回落（见 gpui-kit 官方文档「Start with the default
/// source」一节）。`list` 合并、排序、去重，让调用方看到的键集合
/// 与 `load` 能服务的一致。
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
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
    fn flint_icons_declares_49_icons() {
        let listed = FlintIcons.list("icons/").expect("FlintIcons.list 应成功");
        assert_eq!(
            listed.len(),
            FLINT_ICON_COUNT,
            "FlintIcons 应恰好声明 49 个图标，当前 {} 个",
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
        // 合并后去重：49 个额外图标可能与默认 101 部分重叠（如 Search），
        // 因此只断言下界（≥ 默认 101）与上界（≤ 101 + 49），不写死总数；
        // 但 49 个额外路径必须全部在列。
        assert!(listed.len() >= 101, "合并列表不应少于默认 101 个");
        assert!(listed.len() <= 101 + FLINT_ICON_COUNT);
        for path in FlintIcons.list("icons/").expect("FlintIcons.list 应成功") {
            assert!(listed.contains(&path), "合并列表应包含额外图标 {path}");
        }
    }

    #[test]
    fn icon_wrapper_constructs_without_app() {
        // 统一封装只是构造元素，不需要 App 上下文。
        let _ = icon(IconName::Search);
        let _ = icon(IconName::GitBranch);
    }
}
