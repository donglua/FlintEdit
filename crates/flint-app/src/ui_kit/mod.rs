//! [`ui_kit`] 防腐层的统一二次导出。
//!
//! **业务代码禁止直接 `use gpui_kit::...`，也禁止 `use gpui_pre::...`。**
//! 所有第三方 UI 类型必须经这里中转。这样 `gpui-kit` 0.x 的破坏性升级
//! （字段改名、feature 拆分、未来切换到官方 GPUI crate）只需要改这一个目录。
//!
//! 例外：`main.rs` 需要 `gpui_kit::application()` 启动平台、`gpui_kit::init()`
//! 初始化图层，这两处直接引用是必要的——它们是**入口**而非业务渲染代码。

pub mod components;
pub mod editor_host;
pub mod icons;
pub mod motion;
pub mod theme;

/// 业务代码统一从这里拿 GPUI 类型。
///
/// **为什么不直接 `use gpui_kit::*`：** `gpui.rs` 第 94 行是
/// `pub use test::*;`，其中包含一个也叫 `test` 的 proc-macro（GPUI 的 UI
/// 测试框架入口）。glob 导入后它会**遮蔽 Rust 内置的 `#[test]` 属性**，
/// 导致每个测试模块在 `--test` 构建下都走 proc-macro 展开路径，
/// 最终撞到 rustc 递归上限（实测表现为 SIGBUS 或
/// `recursion limit reached while expanding #[test]`）。
///
/// 显式列举同时把「业务代码可以用哪些 GPUI 类型」变成可审计的清单——
/// 这正是防腐层该有的样子：上游新增类型不会自动流进来。
pub mod prelude {
    pub use gpui_kit::{
        div, img, px, relative, rgb, rgba, size, transparent_black, white, Action, Animation,
        AnimationExt as _, AnyElement, AnyView, App, AppContext as _, Bounds, BoxShadow,
        ClickEvent, Context, Div, DragMoveEvent, ElementId, Entity, EntityId, EventEmitter,
        ExternalPaths, FocusHandle, Focusable, Hsla, Image, ImageFormat, ImageSource, Img,
        InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, Menu, MenuItem, MouseButton,
        MouseDownEvent, MouseMoveEvent, MouseUpEvent, NativeView, ParentElement as _,
        PathPromptOptions, Pixels, Point, Render, RenderImage, RenderOnce, ScrollDelta,
        ScrollEvent, SharedString, SpringAnimation, SpringConfig, Stateful,
        StatefulInteractiveElement as _, Styled as _, Subscription, SystemMenuType, Task,
        WeakEntity, Window, WindowAppearance, WindowBackgroundAppearance, WindowOptions,
    };

    // Canvas 与路径绘制。目前只有 Commit 拓扑图（`views/git_graph.rs`）用到，
    // 但必须走这里中转：`Canvas` / `PathBuilder` 的签名属于
    // 官方 `gpui` 0.x 会变的低层 API。
    //
    // `fill` 是自由函数（画矩形 quad），`PathBuilder` 负责折线与曲线；
    // 两者配合即可画出泳道连线和提交节点，无需自建 Element。
    pub use gpui_kit::{canvas, fill, Corners, Edges, PathBuilder};

    // 窗口句柄与标题栏选项在 `window.rs` / `platform.rs`，经 app::* 与
    // platform::* 导出到 gpui 根命名空间。
    pub use gpui_kit::{
        point, uniform_list, AnyWindowHandle, TaskExt as _, TitlebarOptions, WindowBounds,
        WindowControlArea,
    };

    // 字体构造与字体描述。只有 `ui_kit/theme.rs` 的等宽字体探测用到：
    // 需要 `font(name)` 造一个 `Font` 交给 `TextSystem::resolve_font`
    // 判断该族名是否真的安装（见 `theme::mono_font_family`）。
    pub use gpui_kit::{font, Font};

    // 组件库。只放业务代码实际用到的。
    pub use gpui_kit::component::button::{Button, ButtonVariants as _};
    // `PanelHandle` 必须显式放行：dock 的 `DockLayout::panel()` 与
    // `DockArea::add_panel()` 收裸 `Entity<P>` 后会 `Arc::new(panel)`，
    // 渲染侧拿不到本 crate 的标题而回落到 `panel_name()`，Tab 上就会显示
    // `flint-changes` 这类内部注册名。带标题的注册路径只有
    // `panel_view()` / `add_panel_view()`，它们的入参是 `PanelHandle`。
    pub use gpui_kit::component::dock::{
        BasePanel, DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, Panel, PanelEvent,
        PanelHandle, PanelId, PanelStyle,
    };
    pub use gpui_kit::component::input::{
        Copy, Cut, DefinitionProvider, Editor, EditorState, Input, InputEvent, InputState, Paste,
        Position, Redo, Replace, Rope, RopeExt as _, Search, SelectAll, Textarea, TextareaState,
        Undo,
    };
    // gpui-kit 1.2 新增的 `input::Rename` / `input::SelectNextOccurrence`
    // / `input::SelectAllOccurrences` 刻意不放行：
    // - `Rename` 是符号重命名入口，需要 `RenameProvider`（真实 LSP）
    //   才能工作；FlintEdit 没有该 provider，自有重命名走文件树
    //   F2 与分支 / 标签弹窗的输入流（不是 GPUI Action），与
    //   `input` 命名空间的 `Rename` 不冲突、不混用。
    // - 多光标选词由应用层 `flint::SelectNextOccurrence`（Cmd/Ctrl+D）
    //   实现，与组件层同名动作命名空间不同；组件层动作没有默认
    //   键位、FlintEdit 也不派发它，不会出现双重处理。
    // 将来接真实 LSP 重命名 / 补全时再按需放行并单独评估键位。
    pub use gpui_kit::component::label::Label;
    // Tooltip 气泡视图：只由 `components::tooltip` 构造，业务代码经
    // `attach_tooltip` / `FlintButton::tooltip` 挂载，不直接用本类型。
    pub use gpui_kit::component::tooltip::Tooltip;
    // 模态焦点陷阱：Tab 在浮层内循环。只在工作台浮层挂载处用。
    pub use gpui_kit::base::FocusTrapElement as _;
    // 右键菜单：GitGraph 提交行需要它（checkout / cherry-pick / revert /
    // tag / reset）。用库提供的能力而不是自建浮层 —— 定位、点击外部关闭、
    // 键盘导航（Shift+F10）都已实现好，自己写一遍只会漏掉其中几项。
    pub use gpui_kit::component::menu::{
        ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem,
    };
    pub use gpui_kit::component::theme::Theme;
    pub use gpui_kit::component::Sizable as _;
    pub use gpui_kit::{ScrollStrategy, UniformListScrollHandle};
    // 双击标题栏缩放（macOS Overlay Titlebar 拖拽区）。
    pub use gpui_kit::component::InteractiveElementExt as _;

    // Markdown 预览富文本：`StyledText` 高亮区间 + 等宽字体覆盖，
    // 以及预览列的滚动句柄。业务代码不直接 `use gpui_kit`，经此中转。
    pub use gpui_kit::{
        ClipboardItem, FontStyle, FontWeight, HighlightStyle, ScrollHandle, StrikethroughStyle,
        StyledText, UnderlineStyle,
    };

    // 图片元素样式（解码失败占位等）。`img` 本身已在上方导出，
    // 其样式方法在 `StyledImage` trait 上，须一并放行。
    pub use gpui_kit::StyledImage as _;

    pub use crate::ui_kit::theme::FlintEditColors;

    // 图标与原语（Phase 1）：业务代码经这里消费，不直接 `use gpui_kit`。
    pub use crate::ui_kit::components::{
        apply_list_row_state, attach_tooltip, button_style_for, card_section_title, checkbox,
        checkbox_box, chip, clamp_ratio_range, empty_state, group_card, group_card_style,
        indeterminate_progress, linear_progress, list_row_style, menu_item_shell, nav_item,
        nav_item_style, overlay_backdrop, overlay_card, overlay_card_with_radius, panel_header,
        pill, ratio_at_pointer, search_bar_shell, segmented_progress, split_divider, switch,
        tooltip_label, ButtonSize, ButtonStyle, ButtonVariant, ChipKind, FlintButton,
        GroupCardStyle, ListRowState, MenuItemState, NavItemStyle, OverlayFocus, PillTone,
        SplitDirection, SplitGeometry, SplitPane, SPLIT_DIVIDER_HIT_PX,
    };
    pub use crate::ui_kit::icons::{icon, AppAssets, FlintIconName, FlintIcons};
    // 条件链式构造扩展（本文件自己实现的，见下方 `FluentView`）。
    pub use crate::ui_kit::FluentView as _;
}

/// 单个模块内的便捷别名，省掉每个文件重复写 `use crate::ui_kit::prelude::*`。
pub(crate) use prelude::*;

/// 条件链式构造扩展。
///
/// 为什么自己写一个：GPUI 里同名能力在 `gpui::util::FluentBuilder`，但那
/// 个模块在上游是**私有**的（`mod util;`），只有 `FutureExt` / `Timeout`
/// 被 re-export。因此业务代码根本
/// `use` 不到它。
///
/// 与其在每个视图里写 `let mut d = div(); if cond { d = d.child(..) }`，
/// 不如把这层模板提供一次。方法签名刻意与上游同名同义，将来若上游公开
/// 该 trait，删掉这里即可、调用点无需改动。
pub trait FluentView: Sized {
    /// 条件成立时才应用 `then`。
    fn when(self, condition: bool, then: impl FnOnce(Self) -> Self) -> Self {
        if condition {
            then(self)
        } else {
            self
        }
    }

    /// 条件成立时应用 `then`，否则应用 `else_fn`。
    fn when_else(
        self,
        condition: bool,
        then: impl FnOnce(Self) -> Self,
        else_fn: impl FnOnce(Self) -> Self,
    ) -> Self {
        if condition {
            then(self)
        } else {
            else_fn(self)
        }
    }

    /// `Some` 时把值交给 `then`。
    fn when_some<T>(self, value: Option<T>, then: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(v) => then(self, v),
            None => self,
        }
    }

    /// `None` 时才应用 `then`。
    fn when_none<T>(self, value: &Option<T>, then: impl FnOnce(Self) -> Self) -> Self {
        if value.is_none() {
            then(self)
        } else {
            self
        }
    }
}

impl<T> FluentView for T {}

/// 一次性的 UI 图层初始化。
///
/// 包一层是为了让 `main.rs` 不必知道 `gpui_kit::init` 之外还有哪些图层要初始化。
/// 将来 `gpui-kit` 若把初始化拆成多个函数，只改这里。
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    theme::install(cx);
}

/// 应用级数据目录。
///
/// macOS 上是 `~/Library/Application Support/FlintEdit`。
/// 之所以自己拼而不引 `directories` crate：只需要拼装，不需要跨平台路径推导表，
/// 多一个依赖会直接进包体，而这里只需要拼路径。
pub fn app_data_dir() -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("FlintEdit");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return std::path::PathBuf::from(appdata).join("FlintEdit");
        }
    }
    // Linux 与兜底：遵循 XDG Base Directory。
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return std::path::PathBuf::from(xdg).join("flintedit");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return std::path::PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("flintedit");
    }
    std::env::temp_dir().join("flintedit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_data_dir_is_absolute_and_named() {
        let dir = app_data_dir();
        assert!(dir.is_absolute(), "数据目录必须是绝对路径: {dir:?}");
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert_eq!(name, "flintedit", "目录名应为 flintedit/FlintEdit");
    }
}
