//! Tooltip 原语：悬停提示的统一挂载点。
//!
//! 定位、延迟与翻转由 GPUI 的 tooltip 图层负责，气泡外观走组件库
//! `Tooltip`（底色取主题 `popover`，已在 `theme::apply` 同步为
//! `surface_overlay`，深浅两套自动跟随）。本模块只收敛三件事：
//!
//! - 显示延迟全应用一致（[`TOOLTIP_DELAY`]），调用方不自造数值；
//! - 文案拼装统一（[`tooltip_label`]：动作名 + 可选快捷键）；
//! - 挂载写法统一（[`attach_tooltip`]），业务代码不直接碰
//!   组件库的 `Tooltip` 类型。
//!
//! 禁用态按钮同样可挂：禁用只去掉悬停底色与手型指针，命中盒仍在
//! （调用方照常挂 `on_click`，点击由业务层守卫拦截），悬停即可
//! 说明禁用理由，不必再在界面上常驻一行解释文字。

use std::time::Duration;

use crate::ui_kit::prelude::*;

/// 悬停多久后显示 Tooltip。450ms 是桌面应用的常用量级：扫过
/// 工具栏时不闪烁，停下找功能时又不觉得迟钝。
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(450);

/// Tooltip 文案：`动作名` 或 `动作名  快捷键`。
///
/// 快捷键只出现在 Tooltip 与菜单标注里，轨上 / 按钮上不常驻小字，
/// 避免窄控件被快捷键文案挤占。
pub fn tooltip_label(label: &str, shortcut: Option<&str>) -> String {
    match shortcut {
        Some(shortcut) if !shortcut.is_empty() => format!("{label}  {shortcut}"),
        _ => label.to_string(),
    }
}

/// 给任意可交互元素挂 Tooltip（图标按钮、NavRail 项、禁用按钮等）。
///
/// 元素须有命中盒（挂了 `on_click` / 悬停样式 / `id` 之一即可），
/// 否则 GPUI 无从判定悬停。空文案直接返回原元素，不挂空泡。
pub fn attach_tooltip<E: InteractiveElement>(el: E, text: impl Into<SharedString>) -> E {
    let text: SharedString = text.into();
    if text.is_empty() {
        return el;
    }
    // 流式 `.tooltip()` 只在 `StatefulInteractiveElement` 上（要求
    // 先有 id），而 `FlintButton::render` 返回裸 `Div`、id 由调用方
    // 之后链式补。用命令式 `interactivity()` 等价 API 挂载，两种
    // 形态都能用；悬停判定靠命中盒，与 id 无关。
    let mut el = el;
    el.interactivity().tooltip_show_delay(TOOLTIP_DELAY);
    el.interactivity()
        .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx));
    el
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_with_and_without_shortcut() {
        assert_eq!(tooltip_label("Files", Some("Ctrl+1")), "Files  Ctrl+1");
        assert_eq!(tooltip_label("Files", None), "Files");
        assert_eq!(tooltip_label("Files", Some("")), "Files");
    }

    #[test]
    fn attach_constructs_without_app() {
        // 构造即纯函数：不需要 App 上下文，气泡在悬停时才建。
        let _ = attach_tooltip(div().id("tip-host"), "提示");
        let _ = attach_tooltip(div().id("tip-empty"), "");
    }
}
