//! 浮层原语（Phase 1；Phase 2 接入 `BoxShadow` 阴影与焦点往返）。
//!
//! 两部分：
//!
//! 1. [`overlay_card`] / [`overlay_backdrop`]：浮层卡片与全屏遮罩的
//!    渲染（`surface_overlay` 底 + `border_strong` 边框 + 遮罩
//!    `backdrop` + `theme::overlay_shadow` 单层投影，下偏 8px / 模糊
//!    12px / 颜色取色板 `shadow`；模糊取 CSS 24px 的一半，见该函数注释）。
//! 2. [`OverlayFocus`]：浮层开关时的焦点往返状态机——打开前记住
//!    当前焦点，关闭后把焦点还回去。
//!
//! ## 为什么焦点要自建状态机
//!
//! gpui 里**没有** `remember_focus`（RFC §4.1 已核实）。gpui-kit
//! Focus Guide（gpui-kit 1.0 / 官方 gpui 0.3.0）给出的模态流程是四步，全部要
//! 调用方显式做，本模块只把「记住 / 归还」这一步收成状态机：
//!
//! 1. 打开时存 `window.focused(cx)`（当前窗口的焦点句柄）；
//! 2. 渲染浮层，并把焦点移进浮层内第一个可用控件（不靠 trap 代劳）；
//! 3. 关闭时只在原目标仍是合适渲染目标时恢复，否则选当前 fallback
//!    （如打开浮层的那个控件）；
//! 4. Tab 双向、Esc、指针点击、原目标消失都要测（Mac UI 集成测试）。
//!
//! Tab 限制在浮层内用 gpui-kit 的 `.focus_trap(id, &handle)`，
//! 那是容器的渲染期方法，不属于本状态机；Phase 2 在浮层容器上接。
//!
//! 零业务依赖：只读 [`FlintEditColors`] 与 [`FocusHandle`]，
//! 不 `use` 任何 `flint-core` 或 Git 类型。返回 `Div`。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 浮层开关时的焦点往返状态机。
///
/// 用法（在拥有浮层的实体里）：
///
/// ```ignore
/// // 打开浮层时：
/// self.overlay_focus.capture_from(window, cx);
/// // 关闭浮层时（Esc / 点击遮罩 / 确认后）：
/// self.overlay_focus.restore_to(window, cx);
/// ```
#[derive(Debug, Default)]
pub struct OverlayFocus {
    /// 打开前获得焦点的句柄；`None` 表示浮层未打开或打开时本无焦点。
    previous: Option<FocusHandle>,
    /// 浮层当前是否打开。
    open: bool,
}

impl OverlayFocus {
    /// 未打开的初始状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 浮层是否打开。
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// 打开浮层：记住当前焦点（`cx.focused()` 的返回值）。
    ///
    /// 直接传 `Option<FocusHandle>` 而不是在内部读 `cx`，是为了让
    /// 状态转移可单测；读当前焦点的薄封装见 [`OverlayFocus::capture_from`]。
    pub fn capture(&mut self, previous: Option<FocusHandle>) {
        self.previous = previous;
        self.open = true;
    }

    /// 打开浮层：从当前窗口读焦点并记住（gpui-kit Focus Guide：
    /// `window.focused(cx)` 是保存打开前目标的官方写法）。
    pub fn capture_from(&mut self, window: &Window, cx: &App) {
        self.capture(window.focused(cx));
    }

    /// 关闭浮层并取出应恢复的焦点（取后状态复位，可重复开关）。
    ///
    /// 返回 `None` 有两种情况：浮层本来就没打开，或打开时本无焦点。
    /// 两种情况都不应再调 `window.focus`。
    pub fn restore(&mut self) -> Option<FocusHandle> {
        self.open = false;
        self.previous.take()
    }

    /// 关闭浮层并把焦点还给打开前的句柄（有句柄时才调 `window.focus`）。
    ///
    /// 签名按 gpui-kit Focus Guide：`window.focus(&handle, cx)`
    ///（`handle.focus(window, cx)` 的等价写法）。
    pub fn restore_to(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(handle) = self.restore() {
            window.focus(&handle, cx);
        }
    }

    /// 关闭浮层但不恢复焦点（调用方已明确把焦点交给别处时用）。
    pub fn dismiss(&mut self) {
        self.open = false;
        self.previous = None;
    }
}

/// 浮层卡片：`overlay_card(vec![...], &palette)`。
///
/// `surface_overlay` 底 + `border_strong` 边框 + 圆角 + 单层投影；
/// 内容由调用方给。定位（居中 / 锚定在触发点下）由调用方在外层定，
/// Phase 1 不假装知道浮层应出现在哪。
pub fn overlay_card(children: Vec<AnyElement>, palette: &FlintEditColors) -> Div {
    overlay_card_with_radius(children, palette, crate::ui_kit::theme::RADIUS_XL)
}

/// 指定圆角档位的浮层卡片（docs/DESIGN.md §8 浮层分档）：
/// 对话框 / Settings 模态 `RADIUS_2XL`，命令面板与大型
/// Popover `RADIUS_XL`，菜单与小型 Popover `RADIUS_LG`。
pub fn overlay_card_with_radius(
    children: Vec<AnyElement>,
    palette: &FlintEditColors,
    radius: f32,
) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .rounded(px(radius))
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.surface_overlay)
        .shadow(crate::ui_kit::theme::overlay_shadow(palette))
        .overflow_hidden();
    for child in children {
        card = card.child(child);
    }
    card
}

/// 全屏遮罩：`overlay_backdrop(&palette)`，盖在浮层之下、内容之上。
///
/// 点击遮罩关闭浮层是调用方的行为（在实体里挂 `.on_click(...)`），
/// 本函数只给底色与尺寸。
pub fn overlay_backdrop(palette: &FlintEditColors) -> Div {
    div().size_full().bg(palette.backdrop)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 注意：`FocusHandle` 只能由 `cx.focus_handle()` 创建（gpui
    // 的 `FocusHandle::new` 是 `pub(crate)`，且没有 `Default` 实现），
    // 纯单测拿不到真实句柄。因此这里只测状态转移（打开/关闭/丢弃、
    // 未打开时 restore 为 None）；带真实句柄的往返（`capture_from` →
    // `restore_to`）按 Focus Guide 的要求走 Mac UI 集成测试
    //（Tab 双向、Esc、原目标消失），不在纯单测里伪造句柄。
    #[test]
    fn overlay_focus_state_transitions_without_window() {
        let mut focus = OverlayFocus::new();
        assert!(!focus.is_open());
        // 未打开时 restore 不应返回任何句柄。
        assert!(focus.restore().is_none());

        // 打开时无焦点（None）也要能正常开关。
        focus.capture(None);
        assert!(focus.is_open());
        assert!(focus.restore().is_none());
        assert!(!focus.is_open());
        // 关闭后可再次打开。
        focus.capture(None);
        assert!(focus.is_open());
    }

    #[test]
    fn overlay_focus_dismiss_drops_previous() {
        let mut focus = OverlayFocus::new();
        focus.capture(None);
        focus.dismiss();
        assert!(!focus.is_open());
        assert!(focus.restore().is_none());
    }

    #[test]
    fn overlay_card_and_backdrop_render_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = overlay_card(vec![div().child("内容").into_any_element()], &palette);
        let _ = overlay_card_with_radius(vec![], &palette, crate::ui_kit::theme::RADIUS_2XL);
        let _ = overlay_card_with_radius(vec![], &palette, crate::ui_kit::theme::RADIUS_LG);
        let _ = overlay_backdrop(&palette);
    }
}
