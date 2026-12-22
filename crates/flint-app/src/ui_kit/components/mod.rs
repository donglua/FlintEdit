//! 零业务依赖原语（Phase 1）。
//!
//! 各原语只依赖 `ui_kit` 自身（主题、图标）与 gpui-kit 的
//! `prelude`，**严禁** `use` 任何 `flint-core` 或 Git 业务类型；
//! `workbench/` 与 `views/` 消费主题、图标、原语时只经由 `ui_kit`。
//!
//! 原语返回 `Div`（不返回实体）：行为（点击、拖拽、焦点）由拥有
//! 它们的实体在渲染时链式挂接，原语不发明回调类型。

pub mod button;
pub mod card;
pub mod checkbox;
pub mod chip;
pub mod empty_state;
pub mod list_row;
pub mod menu_item;
pub mod overlay;
pub mod panel_header;
pub mod pill;
pub mod progress;
pub mod search_bar;
pub mod split_pane;
pub mod switch;
pub mod tooltip;

pub use button::{
    style_for as button_style_for, ButtonSize, ButtonStyle, ButtonVariant, FlintButton,
};
pub use card::{
    card_section_title, group_card, group_card_style, nav_item, nav_item_style, GroupCardStyle,
    NavItemStyle,
};
pub use checkbox::{checkbox, checkbox_box, checkbox_box_style, CHECKBOX_SIZE};
pub use chip::{chip, chip_disabled, chip_style, ChipKind, ChipStyle, CHIP_HEIGHT};
pub use empty_state::empty_state;
pub use list_row::{apply_list_row_state, list_row_style, ListRowState, ListRowStyle};
pub use menu_item::{
    menu_item_shell, menu_item_style, MenuItemState, MenuItemStyle, MENU_ITEM_HEIGHT,
};
pub use overlay::{overlay_backdrop, overlay_card, overlay_card_with_radius, OverlayFocus};
pub use panel_header::{panel_header, PANEL_HEADER_HEIGHT};
pub use pill::{pill, pill_style, PillTone};
pub use progress::{
    clamp_fraction, indeterminate_progress, linear_progress, segmented_progress, PROGRESS_HEIGHT,
};
pub use search_bar::{search_bar_shell, search_bar_style, SearchBarStyle, SEARCH_BAR_HEIGHT};
pub use split_pane::{
    clamp_ratio, clamp_ratio_range, ratio_at_pointer, split_divider, SplitDirection, SplitGeometry,
    SplitPane, SPLIT_DIVIDER_HIT_PX, SPLIT_RATIO_MAX, SPLIT_RATIO_MIN,
};
pub use switch::{switch, switch_disabled, switch_style, SwitchStyle};
pub use tooltip::{attach_tooltip, tooltip_label, TOOLTIP_DELAY};
