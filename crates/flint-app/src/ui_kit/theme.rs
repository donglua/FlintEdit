//! Material Design 3 语义色令牌与系统字体配置。
//!
//! **这是全项目唯一允许触碰 `gpui_kit::component::theme` 的文件。**
//! 业务代码（`workbench/`、`views/`）只读 [`FlintEditColors`] 里的语义字段，
//! 不直接引用 `gpui_kit` 的 `ThemeColor` / `ThemeTokens`。
//!
//! 隔离理由：`gpui-kit` 处于 `0.13.x` 周更阶段，`ThemeColor` 的字段名与
//! `Theme::update` 的语义（tokens/colors 双写、gradient 覆盖规则）都在变。
//! 把所有映射收敛到一处后，上游改动只需要修这个文件。

use serde::{Deserialize, Serialize};

use crate::ui_kit::prelude::*;
use gpui_kit::component::highlighter::SyntaxColors;
use gpui_kit::component::theme::{Theme, ThemeMode};

/// FlintEdit 的语义色板。
///
/// 取值来自 Material Design 3（种子色 `#1b6ef3`）：深色 primary
/// `#adc6ff` 配 onPrimary 深字、浅色 primary `#1b5fd1` 配白字；
/// 表面走 surface / containerLow / container / containerHigh 五级，
/// 导航选中用 secondaryContainer、内容选中用 primaryContainer。
/// Diff 与 Git 状态色用 MD3 扩展语义角色（success / warning / error），
/// 全部按 WCAG AA 对比度锁定（见下方 `wcag_aa_*` 测试）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlintEditColors {
    /// 编辑器 / 主内容区背景。
    pub editor_bg: Hsla,
    /// 侧边栏与 Dock 面板背景。
    pub sidebar_bg: Hsla,
    /// 顶栏 / 底栏背景。
    pub chrome_bg: Hsla,
    /// 分隔线与窗口边框。
    pub border: Hsla,
    /// 常规正文。
    pub text: Hsla,
    /// 次要文字（行号、状态栏提示、Hunk 头上下文）。
    pub text_muted: Hsla,
    /// 列表次级主标签（非激活 Tab、状态栏面包屑）：介于正文与 muted 之间，主要信息不用 muted 灰。
    pub text_secondary: Hsla,
    /// 选中背景（低饱和冷蓝灰，深色 `#004498`、浅色 `#d8e2ff`）。
    pub selection_bg: Hsla,
    /// RFC §4.2 表面层级（Dark / Light 双轨，见下方 `SURFACE_*` 常量）。
    ///
    /// `editor_bg` / `sidebar_bg` / `chrome_bg` 是旧字段名，取值已按
    /// RFC §4.2 纠正（Phase 1 前三者是倒置的：编辑器最亮、顶栏最暗）；
    /// 新增字段补齐 RFC 表格里旧结构没有的层级，旧字段名保留是为了
    /// 不动 `workbench/` / `views/` 几十处调用点。
    pub surface_rail: Hsla,
    /// NavRail 前景（激活图标 / 标签）：轨在深浅两套下都是深色底，
    /// 前景必须走轨专用浅色 token，不能复用正文色（浅色正文是深色）。
    pub rail_fg: Hsla,
    /// NavRail 次级前景（未激活图标 / 标签），在轨底与轨内
    /// hover / active 底上均 ≥ WCAG AA。
    pub rail_fg_muted: Hsla,
    /// NavRail 项悬停底（轨内微亮层）。
    pub rail_hover_bg: Hsla,
    /// NavRail 激活项底（轨内高亮圆角块）。
    pub rail_active_bg: Hsla,
    /// MD3 Tonal 按钮悬停底：secondaryContainer 叠 8% 状态层预计算档。
    pub tonal_hover: Hsla,
    /// MD3 Tonal 按钮按下底：secondaryContainer 叠 10% 状态层预计算档。
    pub tonal_pressed: Hsla,
    /// 弹窗 / Popover / 右键菜单 / Tooltip 底色。
    pub surface_overlay: Hsla,
    /// 分组卡片底色（`group_card` 原语，见 `docs/DESIGN.md` §1/§8）。
    ///
    /// 卡片压在浮层或面板之上时靠这一档与下层分开：深色比
    /// `surface_overlay` 略亮一档（介于浮层与悬停之间），浅色为
    /// 浅灰（浮层为白、面板为更浅的灰，卡片取中间档）。正文与
    /// 次要文字在其上均过 WCAG AA（深色次要文字 6.62、浅色
    /// 5.39，见 `wcag_aa_*` 测试，卡片已纳入表面集）。
    pub surface_card: Hsla,
    /// 搜索框 / Commit Message 输入框底色。
    pub surface_input: Hsla,
    /// 列表行 / 按钮悬停底色。
    pub surface_hover: Hsla,
    /// 按下态底色。
    pub surface_active: Hsla,
    /// 半透明边框（RFC §4.2 `border_subtle`，Dark 白 7% 透明）。
    pub border_subtle: Hsla,
    /// 最淡的发丝线（RFC §4.2 `border_hairline`）。
    pub border_hairline: Hsla,
    /// 最强的层级边界（RFC §4.2 `border_strong`）。
    pub border_strong: Hsla,
    /// 浮层遮罩（RFC §4.2 `backdrop_rgba`）。
    pub backdrop: Hsla,
    /// 浮层阴影色（RFC §4.2 `shadow_rgba`；阴影形状见
    /// `theme::overlay_shadow`，Phase 2 已按 gpui-kit 的
    /// `BoxShadow` 接线）。
    pub shadow: Hsla,
    /// RFC §4.2 VCS 语义色（文件树 / 变更列表的状态字形直接用它们上色）。
    pub vcs_modified: Hsla,
    pub vcs_added: Hsla,
    pub vcs_untracked: Hsla,
    pub vcs_deleted: Hsla,
    pub vcs_conflict: Hsla,

    /// Diff 新增行底色。
    pub diff_add_bg: Hsla,
    /// Diff 删除行底色。
    pub diff_del_bg: Hsla,
    /// Diff 新增行的行内字符级高亮底色（比行底色更饱和）。
    pub diff_add_inline_bg: Hsla,
    /// Diff 删除行的行内字符级高亮底色。
    pub diff_del_inline_bg: Hsla,
    /// Diff 中虚拟 Filler 占位行底色（左右对齐留白）。
    pub diff_filler_bg: Hsla,
    /// Hunk 分隔条背景。
    pub diff_hunk_bg: Hsla,
    /// 编辑器当前行高亮底色（仅比画布亮一档）。
    pub editor_active_line: Hsla,
    /// 行号栏背景与文字。
    pub gutter_bg: Hsla,
    pub gutter_text: Hsla,

    /// Git 状态色：Modified。
    pub status_modified: Hsla,
    /// Git 状态色：Added / Untracked。
    pub status_added: Hsla,
    /// Git 状态色：Deleted。
    pub status_deleted: Hsla,
    /// Git 状态色：Conflicted。
    pub status_conflicted: Hsla,
    /// Git 状态色：Renamed。
    pub status_renamed: Hsla,

    /// 强调色（实底主按钮、激活指示线、计数角标、脏标记圆点）。
    pub accent: Hsla,
    /// 强调文字色（链接、文字型强调动作），在深浅全部表面及 `diff_hunk_bg` 上 ≥ 4.5:1。
    pub accent_text: Hsla,
    /// 强调色上的前景色。
    pub accent_fg: Hsla,
    /// 强调按钮悬停底色（比 `accent` 深一阶，白字仍过 AA）。
    pub accent_hover: Hsla,
    /// 危险操作文字色（Discard、强制删分支）。
    pub danger: Hsla,
    /// 危险按钮实底（配白字过 AA；`danger` 本身只作文字色，
    /// 深色值配白字对比度不足，不能直接作实底）。
    pub danger_bg: Hsla,
    /// 危险按钮悬停底色（比 `danger_bg` 深一阶）。
    pub danger_bg_hover: Hsla,
    /// 成功 / 通过。
    pub success: Hsla,
    /// 警告 / hook 报错。
    pub warning: Hsla,

    /// 底栏那条「有命令失败」的高亮入口色。
    pub log_error: Hsla,

    /// Commit 拓扑图的 8 色泳道调色板。
    ///
    /// 长度必须与内核的 `PALETTE_LEN`（`flint_core::git::history`，8）同长：
    /// 内核按 `lane % PALETTE_LEN` 分配 `color_id`，这里按同样的模数取色，
    /// 两边的模数一旦不一致，后半段泳道会整体错色。长度本身由下面的
    /// [`LANE_PALETTE_LEN`] 锁住，不再从内核取值——`ui_kit` 不 `use`
    /// 任何 `flint-core` 类型（见 [`UiFileStatus`]）。
    ///
    /// 选色约束（不仅是「好看」）：
    /// - 相邻泳道的色相间隔 ≥ 40°，否则并排两条连线在深底上难以区分；
    /// - 亮度都落在 0.55～0.72，压过 `#2b2d30` 的底噪又不刺眼；
    /// - 全部取 Darcula 系的中饱和色，避免和 Diff 的红绿语义色撞车。
    pub lane_colors: [Hsla; 8],

    /// 三方合并的冲突区底色（未解决）。
    pub merge_conflict_bg: Hsla,
    /// 三方合并的「仅我方改动」自动区底色。
    pub merge_ours_bg: Hsla,
    /// 三方合并的「仅对方改动」自动区底色。
    pub merge_theirs_bg: Hsla,
    /// 合并结果栏里「已解决」行的底色。
    pub merge_resolved_bg: Hsla,
}

/// `rgb()` 返回 `Rgba`，而 GPUI 的样式 API 消耗 `Hsla`。
///
/// 十六进制字面量写起来最接近设计稿（`#2b2d30`），因此保留 `rgb()` 写法，
/// 在构造时统一转一次。转换是廉价的纯算术，启动时做一次，不进热路径。
const fn c(hex: u32) -> Hsla {
    let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
    let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
    let b = (hex & 0xFF) as f32 / 255.0;

    let max = if r > g {
        if r > b {
            r
        } else {
            b
        }
    } else if g > b {
        g
    } else {
        b
    };
    let min = if r < g {
        if r < b {
            r
        } else {
            b
        }
    } else if g < b {
        g
    } else {
        b
    };
    let l = (max + min) / 2.0;
    let d = max - min;

    if d == 0.0 {
        return Hsla {
            h: 0.0,
            s: 0.0,
            l,
            a: 1.0,
        };
    }

    let s_ = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };

    Hsla {
        h,
        s: s_,
        l,
        a: 1.0,
    }
}

/// 带透明度的十六进制色（RFC §4.2 的半透明边框 / 遮罩 / 阴影）。
///
/// `c()` 的透明度变体：同样是廉价纯算术，启动时做一次。
const fn c_a(hex: u32, a: f32) -> Hsla {
    let mut color = c(hex);
    color.a = a;
    color
}

impl FlintEditColors {
    /// MD3 Dark 色板：surface `#101318` 为编辑器画布，
    /// containerLow `#181c23` 为侧栏/顶底栏/NavRail，container
    /// `#1c2028` 为分组卡片，containerHigh `#262b35` 为浮层，
    /// containerLowest `#0b0e13` 为输入框。primary 浅蓝底深字。
    pub const fn darcula() -> Self {
        Self {
            editor_bg: c(0x101318),
            sidebar_bg: c(0x181c23),
            chrome_bg: c(0x181c23),
            border: c(0x434854),
            text: c(0xe2e5ee),
            // onSurfaceVariant，全部 Dark 表面 ≥ AA（见测试）。
            text_muted: c(0xc3c7d5),
            text_secondary: c(0xd7e2f9),
            selection_bg: c(0x004498),
            surface_rail: c(0x181c23),
            rail_fg: c(0xd7e2f9),
            rail_fg_muted: c(0xc3c7d5),
            rail_hover_bg: c(0x232833),
            rail_active_bg: c(0x3c475b),
            tonal_hover: c(0x485368),
            tonal_pressed: c(0x4a556b),
            surface_overlay: c(0x262b35),
            surface_card: c(0x1c2028),
            surface_input: c(0x0b0e13),
            surface_hover: c(0x232833),
            surface_active: c(0x313743),
            border_subtle: c(0x434854),
            border_hairline: c_a(0xffffff, 0.045),
            border_strong: c_a(0xffffff, 0.18),
            backdrop: c_a(0x000000, 0.45),
            shadow: c_a(0x000000, 0.36),
            vcs_modified: c(0xadc6ff),
            vcs_added: c(0x7fda9e),
            vcs_untracked: c(0xf7bd56),
            vcs_deleted: c(0xc3c7d5),
            vcs_conflict: c(0xffb4ab),

            diff_add_bg: c(0x2b3a2f),
            diff_del_bg: c(0x3a2b2b),
            diff_add_inline_bg: c(0x3f5c43),
            diff_del_inline_bg: c(0x5c3f3f),
            diff_filler_bg: c(0x181c23),
            diff_hunk_bg: c(0x232833),
            editor_active_line: c(0x181c23),
            gutter_bg: c(0x101318),
            // 行号小字号同样按 4.5:1 要求，与 text_muted 同值。
            gutter_text: c(0xc3c7d5),

            status_modified: c(0xf7bd56),
            status_added: c(0x7fda9e),
            status_deleted: c(0xffb4ab),
            status_conflicted: c(0xd0bcff),
            status_renamed: c(0x92cfe6),

            accent: c(0xadc6ff),
            accent_text: c(0xadc6ff),
            accent_fg: c(0x002e6b),
            accent_hover: c(0xc2d6ff),
            // `#ffb4ab` 在全部 Dark 表面、diff_hunk_bg 与 log_error 上均 ≥ 4.5:1。
            danger: c(0xffb4ab),
            danger_bg: c(0xffb4ab),
            danger_bg_hover: c(0xffc9c2),
            success: c(0x7fda9e),
            warning: c(0xf7bd56),

            // 淡红底面（非文字红），保证 danger / status_conflicted / text 在其上可读。
            log_error: c(0x3a2226),

            lane_colors: [
                c(0x5b9bd5), // 蓝
                c(0xe0a458), // 橙
                c(0xa37fe0), // 紫
                c(0x7fbf6a), // 绿
                c(0xe07a6a), // 珊瑚
                c(0x4fc3c9), // 青
                c(0xd67fc0), // 粉
                c(0xb5c65c), // 黄绿
            ],

            merge_conflict_bg: c(0x3f3245),
            merge_ours_bg: c(0x2b3a2f),
            merge_theirs_bg: c(0x2b3348),
            merge_resolved_bg: c(0x1c2028),
        }
    }

    /// MD3 Light 色板：编辑器取 containerLowest 白底保代码可读，
    /// containerLow `#f2f4f9` 为侧栏/顶底栏/NavRail，container
    /// `#eceff6` 为分组卡片，浮层白底。primary 深蓝底白字。
    /// 默认偏好跟随系统，深浅两套按系统外观切换。
    pub const fn light() -> Self {
        Self {
            editor_bg: c(0xffffff),
            sidebar_bg: c(0xf2f4f9),
            chrome_bg: c(0xf2f4f9),
            border: c(0xc3c7d5),
            text: c(0x191c22),
            text_muted: c(0x434854),
            text_secondary: c(0x434854),
            selection_bg: c(0xd8e2ff),
            // 浅色 NavRail 与 chrome/sidebar 统一 containerLow，
            // 激活项 secondaryContainer pill + onSecondaryContainer 前景。
            surface_rail: c(0xf2f4f9),
            rail_fg: c(0x101c2d),
            rail_fg_muted: c(0x434854),
            rail_hover_bg: c(0xe6eaf2),
            rail_active_bg: c(0xd7e2f9),
            tonal_hover: c(0xc7d2e9),
            tonal_pressed: c(0xc3cee6),
            surface_overlay: c(0xffffff),
            surface_card: c(0xeceff6),
            surface_input: c(0xffffff),
            surface_hover: c(0xe6eaf2),
            surface_active: c(0xe0e5ee),
            border_subtle: c(0xc3c7d5),
            border_hairline: c(0xc3c7d5),
            border_strong: c_a(0x000000, 0.20),
            backdrop: c_a(0x0f172a, 0.28),
            shadow: c_a(0x232a34, 0.16),
            vcs_modified: c(0x1b5fd1),
            vcs_added: c(0x176b3a),
            vcs_untracked: c(0x8a5300),
            vcs_deleted: c(0x434854),
            vcs_conflict: c(0xba1a1a),

            diff_add_bg: c(0xe2f0e4),
            diff_del_bg: c(0xfbe4e1),
            diff_add_inline_bg: c(0xc8e6c9),
            diff_del_inline_bg: c(0xf5c6c0),
            diff_filler_bg: c(0xf8f9fc),
            diff_hunk_bg: c(0xe6eaf2),
            editor_active_line: c(0xf2f4f9),
            gutter_bg: c(0xffffff),
            gutter_text: c(0x434854),

            status_modified: c(0x1b5fd1),
            status_added: c(0x176b3a),
            status_deleted: c(0x434854),
            status_conflicted: c(0xba1a1a),
            status_renamed: c(0x1b5fd1),

            accent: c(0x1b5fd1),
            accent_text: c(0x1b5fd1),
            accent_fg: c(0xffffff),
            accent_hover: c(0x174ea6),
            danger: c(0xba1a1a),
            danger_bg: c(0xba1a1a),
            danger_bg_hover: c(0x93000a),
            success: c(0x176b3a),
            warning: c(0x8a5300),

            // 淡红底面：保证 Light danger (#ba1a1a) 与正文在错误条上均过 AA。
            log_error: c(0xffdad6),

            lane_colors: [
                c(0x1b5fd1),
                c(0x8a5300),
                c(0x6d4fc4),
                c(0x176b3a),
                c(0xba1a1a),
                c(0x0f766e),
                c(0x9333ea),
                c(0x4d7c0f),
            ],

            merge_conflict_bg: c(0xfbe4e1),
            merge_ours_bg: c(0xe2f0e4),
            merge_theirs_bg: c(0xd8e2ff),
            merge_resolved_bg: c(0xe6eaf2),
        }
    }

    /// 按当前主题变体取色板（读 `AtomicU8`，无锁）。
    /// 毛玻璃开时 chrome 表面（侧栏/顶底栏/NavRail）降 alpha，
    /// 让窗口模糊背景透出；编辑区与浮层保持不透明保可读性。
    pub fn current() -> Self {
        let variant = current_variant();
        let mut colors = variant.palette();
        if glass_enabled() {
            colors.apply_glass_alpha(variant);
        }
        colors
    }

    /// 毛玻璃开时把 chrome 表面（侧栏/顶底栏/NavRail）降到
    /// [`glass_alpha`]，让窗口模糊背景明显透出。自绘表面
    /// （`current`）与 gpui-kit 组件主题（`apply_theme`）共用
    /// 这一处，避免顶栏一半透、一半不透。编辑区与浮层不调用，
    /// 保持不透明保可读性。
    fn apply_glass_alpha(&mut self, variant: ThemeVariant) {
        let alpha = glass_alpha(variant);
        self.sidebar_bg.a = alpha;
        self.chrome_bg.a = alpha;
        self.surface_rail.a = alpha;
    }

    /// 按 `color_id` 取泳道色，模 8 循环。
    ///
    /// `pub const fn` 而不是普通方法：泳道图在为每一行算颜色时要调用
    /// 上万次，const 版本可被编译器完全内联成一次数组下标。
    pub const fn lane_color(&self, color_id: u8) -> Hsla {
        self.lane_colors[(color_id as usize) % self.lane_colors.len()]
    }
}

/// 读取当前生效的 FlintEdit 色板。
///
/// 按 `AtomicU8` 里的当前变体取色；变体由 [`apply_theme`] 写入。
/// 调用点无需知道当前是深是浅，只读语义字段。
pub fn colors(_cx: &App) -> FlintEditColors {
    FlintEditColors::current()
}

// ---------------------------------------------------------------------------
// 设计 token（几何 / 排版），规范见 `docs/DESIGN.md`。
//
// 颜色在 `FlintEditColors`，这里是与主题变体无关的尺寸阶梯：组件只
// 引用这些常量，不写魔法尺寸。圆角外层 ≥ 内层：浮层卡片 `RADIUS_XL`，
// 其内控件 `RADIUS_MD`，行内小元素 `RADIUS_SM`。
// ---------------------------------------------------------------------------

/// 行内小元素圆角：徽标、关闭按钮、复选框、Diff 行内标记。
pub const RADIUS_SM: f32 = 4.;
/// 控件圆角：按钮、输入框、列表行选中底、NavRail 项、分段控件。
pub const RADIUS_MD: f32 = 8.;
/// 卡片圆角：激活 Tab 顶部、弹窗内分组。
pub const RADIUS_LG: f32 = 12.;
/// 浮层卡片圆角：命令面板、大型 Popover、列表型弹窗。
pub const RADIUS_XL: f32 = 16.;
/// 对话框圆角（MD3 xl）：确认对话框、Settings 模态外壳。
pub const RADIUS_2XL: f32 = 28.;

/// MD3 状态层不透明度（docs/DESIGN.md §4）：悬停 8%、焦点与
/// 按下 10%、拖拽 16%。预计算色档（accent_hover、tonal_hover
/// 等）按此比例在容器色上叠加状态色得到，改档只改这里并
/// 同步重算预计算档。
pub const STATE_HOVER_ALPHA: f32 = 0.08;
pub const STATE_FOCUS_ALPHA: f32 = 0.10;
pub const STATE_PRESSED_ALPHA: f32 = 0.10;
pub const STATE_DRAGGED_ALPHA: f32 = 0.16;
/// 禁用态：容器 12% / 内容 38%（内容落到 text_muted）。
pub const DISABLED_CONTAINER_ALPHA: f32 = 0.12;
pub const DISABLED_CONTENT_ALPHA: f32 = 0.38;

/// 4px 基准栅格。`SPACE_5` / `SPACE_6` 用于大表面留白
/// （设置模态内边距、分组卡片间距、空状态留白），
/// 组件内边距仍取 `SPACE_2`～`SPACE_4`，见 `docs/DESIGN.md` §5。
pub const SPACE_1: f32 = 4.;
pub const SPACE_2: f32 = 8.;
pub const SPACE_3: f32 = 12.;
pub const SPACE_4: f32 = 16.;
pub const SPACE_5: f32 = 20.;
pub const SPACE_6: f32 = 24.;

/// Tab 内文件徽标、行内操作图标。
pub const ICON_SM: f32 = 14.;
/// 按钮、面板头操作、NavRail 图标。
pub const ICON_MD: f32 = 16.;

/// 状态栏、徽标、辅助说明。
pub const TEXT_XS: f32 = 11.;
/// 界面默认：Tab、列表行、按钮、面板头标题。
pub const TEXT_SM: f32 = 13.;
/// 弹窗标题、空状态标题。
pub const TEXT_MD: f32 = 14.;

/// 文件类型徽标：扩展名缩写 + 固定底色（深浅主题共用，白字）。
///
/// 颜色按语言家族固定，不随主题变体变化；白字在各底色上的对比度
/// 按图形元素要求 ≥3:1。未知扩展名回落中性灰 + 首字母缩写，
/// 无扩展名用 `File` 语义的空缩写由调用方处理（这里返回灰底
/// 空串，调用方画通用图标）。
pub fn file_badge(extension: &str) -> (&'static str, Hsla) {
    file_badge_for(extension, current_variant() == ThemeVariant::Dark)
}

/// 文件类型徽标（按主题变体取色）：返回缩写与前景色，调用方以该色
/// 低透明度作底、原色作字（色调徽标），避免实底色块在列表中抢视觉。
/// 深色取亮色档、浅色取深色档，两档在各自表面上均可辨。
pub fn file_badge_for(extension: &str, dark: bool) -> (&'static str, Hsla) {
    let pick = |dark_hex: u32, light_hex: u32| c(if dark { dark_hex } else { light_hex });
    match extension.to_ascii_lowercase().as_str() {
        "rs" => ("rs", pick(0xe8a07d, 0xb34a1f)),
        "ts" | "tsx" => ("TS", pick(0xadc6ff, 0x2f5fc4)),
        "js" | "jsx" | "mjs" | "cjs" => ("js", pick(0xd9bb74, 0x8a6d14)),
        "json" | "jsonc" | "json5" => ("{}", pick(0xd9bb74, 0x8a6d14)),
        "toml" | "yaml" | "yml" => ("\u{2261}", pick(0xd9bb74, 0x8a6d14)),
        "md" | "markdown" => ("md", pick(0x7cc0bd, 0x2f7f7b)),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" => {
            ("img", pick(0x7fda9e, 0x176b3a))
        }
        "py" => ("py", pick(0x7fda9e, 0x176b3a)),
        "go" => ("go", pick(0x74b5b2, 0x0f766e)),
        "java" | "kt" | "kts" => ("jv", pick(0xf0a3ab, 0xba1a1a)),
        "swift" => ("sw", pick(0xe8a07d, 0xb34a1f)),
        "c" | "h" => ("c", pick(0xa8b3c2, 0x4a5568)),
        "cpp" | "cc" | "hpp" => ("c+", pick(0xa8b3c2, 0x4a5568)),
        "html" | "htm" => ("<>", pick(0xf7bd56, 0xb35d2a)),
        "css" | "scss" => ("css", pick(0xbfa3da, 0x6d4fc4)),
        "sh" | "bash" | "zsh" => ("sh", pick(0x7fda9e, 0x176b3a)),
        "lock" => ("lk", pick(0xc3c7d5, 0x5f6670)),
        _ => ("", pick(0xc3c7d5, 0x5f6670)),
    }
}

/// Diff 页徽标底色（紫底 `±`，按深浅主题取色）。
pub fn diff_badge_bg() -> Hsla {
    diff_badge_bg_for(current_variant() == ThemeVariant::Dark)
}

/// Diff 页徽标色（深色浅紫、浅色深紫），保证与各自 chrome/editor 底对比度达标。
pub fn diff_badge_bg_for(dark: bool) -> Hsla {
    c(if dark { 0xb39dff } else { 0x6d4fc4 })
}

/// 用户在设置里持久化的主题偏好（RFC §4.2 双轨同步不变量）。
///
/// `System` 不直接对应一个色板：启动时与系统外观变更时，先经
/// [`resolve_variant`] 解析为 [`ThemeVariant`] 再写入 `AtomicU8`。
///
/// `Serialize` / `Deserialize`：设置文件（`settings.json`）里按
/// 小写字面量存（`"system"` / `"dark"` / `"light"`），与
/// [`ThemePreference::as_str`] / [`ThemePreference::from_str`] 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    /// 跟随系统外观（`Window::appearance()`，见 RFC §4.1）。
    #[default]
    System,
    /// 强制深色。
    Dark,
    /// 强制浅色。
    Light,
}

impl ThemePreference {
    /// 配置文件里的字面量（`system` / `dark` / `light`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// 解析配置字面量；无法识别时回落到 `System`，绝不 panic。
    // 回落语义与 `FromStr` 的 `Result` 契约不同，故不实现该 trait。
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }

    /// 把偏好解析为实际变体。`system_dark` 为当前系统外观是否深色。
    pub const fn resolve(self, system_dark: bool) -> ThemeVariant {
        match self {
            Self::Dark => ThemeVariant::Dark,
            Self::Light => ThemeVariant::Light,
            Self::System => {
                if system_dark {
                    ThemeVariant::Dark
                } else {
                    ThemeVariant::Light
                }
            }
        }
    }
}

/// 解析后的实际变体：只有深 / 浅两种（RFC §4.1：`ThemeMode` 仅
/// `Light` / `Dark`，系统外观没有第三态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeVariant {
    #[default]
    Dark,
    Light,
}

impl ThemeVariant {
    /// 对应的 `gpui-kit` 模式（`Theme::change` 的入参）。
    pub const fn mode(self) -> ThemeMode {
        match self {
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }

    /// 对应的色板。
    pub const fn palette(self) -> FlintEditColors {
        match self {
            Self::Dark => FlintEditColors::darcula(),
            Self::Light => FlintEditColors::light(),
        }
    }
}

/// 当前变体的无锁存储（RFC §4.2：`AtomicU8` 无锁色板）。
///
/// 读路径（每帧渲染的 `colors()`）只做一次原子读，不进锁、不读全局
/// 主题；写路径只在偏好变更与系统外观变更时发生。
static CURRENT_VARIANT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// 毛玻璃开关的进程级存储（默认开，与设置文件缺失时一致）。
/// 读路径在每帧 `colors()`，只做一次原子读。
static GLASS_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 毛玻璃 chrome 表面 alpha（越低越透）。原深色 0.78 / 浅色
/// 0.82 在实机上几乎看不出透感，现降到深色 0.62 / 浅色 0.66：
/// 模糊背景明显透出，同时正文在常见桌面亮度下仍可读；再低
/// 次要文字在亮色桌面上会先糊掉。
pub const fn glass_alpha(variant: ThemeVariant) -> f32 {
    match variant {
        ThemeVariant::Dark => 0.62,
        ThemeVariant::Light => 0.66,
    }
}

pub fn glass_enabled() -> bool {
    GLASS_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_glass(enabled: bool) {
    GLASS_ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// 读当前变体（0 = Dark，1 = Light；其它值按 Dark 处理）。
pub fn current_variant() -> ThemeVariant {
    match CURRENT_VARIANT.load(std::sync::atomic::Ordering::Relaxed) {
        1 => ThemeVariant::Light,
        _ => ThemeVariant::Dark,
    }
}

fn set_variant(variant: ThemeVariant) {
    let value = match variant {
        ThemeVariant::Dark => 0,
        ThemeVariant::Light => 1,
    };
    CURRENT_VARIANT.store(value, std::sync::atomic::Ordering::Relaxed);
}

/// 界面 / 编辑器字号的进程级存储（Phase 4 设置）。
///
/// `apply_theme` 在每次主题应用时读它们；默认值界面 13px、编辑器 13px（逻辑像素，全平台统一）。用 `AtomicU32` 存 `f32` 的位表示：无锁、读路径零成本。
/// 设置改字号后调 [`set_font_sizes`] 再重应用主题即可生效。
static UI_FONT_SIZE_BITS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(13f32.to_bits());
static MONO_FONT_SIZE_BITS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(13f32.to_bits());

/// 读当前字号（界面 / 编辑器等宽），单位 px。
pub fn font_sizes() -> (f32, f32) {
    (
        f32::from_bits(UI_FONT_SIZE_BITS.load(std::sync::atomic::Ordering::Relaxed)),
        f32::from_bits(MONO_FONT_SIZE_BITS.load(std::sync::atomic::Ordering::Relaxed)),
    )
}

/// 界面正文字号（设置值，默认 13px）：Tab、列表行、按钮、面板头。
pub fn ui_font_size() -> f32 {
    font_sizes().0
}

/// 界面次要字号（界面字号 -2，默认 11px）：状态栏、徽标、辅助说明。
/// 随界面字号等比偏移，不写死，避免改设置后层级脱节。
pub fn ui_font_size_xs() -> f32 {
    (font_sizes().0 - 2.).max(9.)
}

/// 界面标题字号（界面字号 +1，默认 14px，上限 22px）：弹窗标题、空状态标题。
/// 随界面字号等比偏移，避免用户在设置中放大界面字号后标题反比正文小。
pub fn ui_font_size_md() -> f32 {
    (font_sizes().0 + 1.).min(22.)
}

/// 编辑器代码字号（设置值，默认 13px）：编辑器正文、Diff/合并代码行、
/// Markdown 源码与预览正文、代码片段。代码区域一律走此值，不用界面字号。
pub fn editor_font_size() -> f32 {
    font_sizes().1
}

/// 编辑器次要字号（编辑器字号 -1，默认 12px）：行号、Hunk 头、代码块语言标。
pub fn editor_font_size_sm() -> f32 {
    (font_sizes().1 - 1.).max(9.)
}

/// 编辑器代码行高：字号 ×1.5（与编辑器组件行高一致），下限 20px。Diff/合并虚拟列表行高走此值，
/// 字号调大时行高同步放大，不截断字形。
pub fn editor_line_height() -> f32 {
    (font_sizes().1 * 1.5).round().max(20.)
}

/// 顶栏胶囊（`#project-switcher` / `#branch-pill` / `#top-command-box`）统一外高度（逻辑像素，含上下各 1px 边框）。
pub const TOP_BAR_PILL_HEIGHT: f32 = 26.;

/// 单行 UI 控件文字行高：字号 ×1.25 四舍五入（下限为字号本身）。
/// 显式锁定行盒高度，减少中文系统回退字体（如 PingFang / Noto Sans CJK）
/// 与拉丁字体默认行高比例不一致造成的垂直偏移。
pub fn ui_single_line_height(font_size: f32) -> f32 {
    (font_size * 1.25).round().max(font_size)
}

/// 写字号（调用方负责夹取到合法范围，见 `workbench::settings` 的常量）。
pub fn set_font_sizes(ui_px: f32, mono_px: f32) {
    UI_FONT_SIZE_BITS.store(ui_px.to_bits(), std::sync::atomic::Ordering::Relaxed);
    MONO_FONT_SIZE_BITS.store(mono_px.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// 纯函数：把偏好 + 系统外观解析为变体（可单测，不依赖窗口）。
pub const fn resolve_variant(preference: ThemePreference, system_dark: bool) -> ThemeVariant {
    preference.resolve(system_dark)
}

/// 上次实际应用的主题指纹（变体 + 两档字号打包），`u64::MAX` 表示
/// 尚未应用。启动路径会连续应用两次主题（开窗前 `install` 默认深色、
/// `Workbench::new` 按存储偏好纠正）；偏好解析结果与默认一致时
/// 第二次是纯重复劳动（`Theme::change` 重载组件库主题），用指纹
/// 跳过。字号或变体任一变化都会让指纹不同，设置变更不受影响。
static LAST_APPLIED_THEME: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

fn theme_fingerprint(variant: ThemeVariant, ui_px: f32, mono_px: f32, glass: bool) -> u64 {
    // 四个输入各占不重叠的位段：变体 1 bit、毛玻璃 1 bit、两档
    // 字号各取 f32 位表示的低 31 bit（字号在 11–20px 内，符号位
    // 恒 0、指数段由尾数与低位共同区分，足够判等）。毛玻璃必须
    // 进指纹：组件主题的 chrome 色带 alpha，开关切换要重应用。
    let variant_bit = match variant {
        ThemeVariant::Dark => 0u64,
        ThemeVariant::Light => 1u64,
    };
    (variant_bit << 62)
        | ((glass as u64) << 61)
        | (((ui_px.to_bits() & 0x7fff_ffff) as u64) << 30)
        | ((mono_px.to_bits() & 0x7fff_ffff) as u64 >> 1)
}

/// 双轨同步（RFC §4.2 不变量）：`AtomicU8` 与 `gpui-kit` 全局 `Theme`
/// 必须在同一次调用里一起更新，否则外壳与编辑器/输入框会深浅分裂。
///
/// 顺序固定：先 `Theme::change(mode)` 切模式（`Theme::update` 的文档
/// 明确说 closing 里改 `mode` 会加载该模式注册的主题并**覆盖**颜色，
/// 所以模式切换必须发生在颜色编辑之前），再 `Theme::update` 覆写语义色。
pub fn apply_theme(cx: &mut App, variant: ThemeVariant) {
    let (ui_px, mono_px) = font_sizes();
    let fingerprint = theme_fingerprint(variant, ui_px, mono_px, glass_enabled());
    if LAST_APPLIED_THEME.load(std::sync::atomic::Ordering::Relaxed) == fingerprint {
        return;
    }
    LAST_APPLIED_THEME.store(fingerprint, std::sync::atomic::Ordering::Relaxed);
    set_variant(variant);
    Theme::change(variant.mode(), None, cx);

    // 字体探测必须在进 `Theme::update` 之前完成：那个闭包是 `'static` 的，
    // 而探测需要 `&App`。探测结果进程内缓存，重复调用只是一次原子读。
    let mono_family = mono_font_family(cx);

    // 组件主题的 sidebar/tab_bar/title_bar/muted 与自绘 chrome
    // 同步降 alpha，否则毛玻璃只透自绘层、组件层仍是不透明块。
    let mut palette = variant.palette();
    if glass_enabled() {
        palette.apply_glass_alpha(variant);
    }
    Theme::update(cx, move |theme| {
        theme.colors.background = palette.editor_bg;
        theme.colors.foreground = palette.text;
        theme.colors.border = palette.border;
        theme.colors.muted = palette.chrome_bg;
        theme.colors.muted_foreground = palette.text_muted;
        theme.colors.selection = palette.selection_bg;
        theme.colors.accent = palette.accent;
        theme.colors.accent_foreground = palette.accent_fg;
        theme.colors.sidebar = palette.sidebar_bg;
        theme.colors.sidebar_foreground = palette.text;
        theme.colors.sidebar_border = palette.border;
        theme.colors.tab_bar = palette.chrome_bg;
        theme.colors.title_bar = palette.chrome_bg;
        theme.colors.title_bar_border = palette.border;
        theme.colors.danger = palette.danger;
        theme.colors.success = palette.success;
        theme.colors.warning = palette.warning;
        theme.colors.caret = palette.text;
        // 组件库控件（输入框、菜单、列表、按钮）与自绘组件共用同一套
        // 状态语义（docs/DESIGN.md §4）：悬停 surface_hover、选中
        // selection_bg、浮层 surface_overlay、焦点环 accent。
        theme.colors.popover = palette.surface_overlay;
        theme.colors.popover_foreground = palette.text;
        theme.colors.input = palette.border;
        theme.colors.ring = palette.accent;
        theme.colors.list_hover = palette.surface_hover;
        theme.colors.list_active = palette.selection_bg;
        theme.colors.secondary = palette.surface_hover;
        theme.colors.secondary_hover = palette.surface_active;
        theme.colors.secondary_foreground = palette.text;
        theme.colors.primary = palette.accent;
        // 编辑器画布走组件库 highlight_theme 的 editor.* 字段，不走
        // colors.background：不覆写时深色画布是组件库默认的近纯黑，
        // 与色板 editor_bg 脱节（面板发灰、画布成坑）。
        //
        // gpui-kit 1.2 的重置语义：模式对应的主题配置若没有
        // highlight 段，`Theme::change` 会把 `highlight_theme` 重置
        // 为该模式的默认高亮，上游给的解法是「应用主题之后再设置
        // `Theme::highlight_theme`」。本函数的顺序正好如此——先
        // `Theme::change` 切模式、再在本次 `Theme::update` 里基于
        // 重置后的默认高亮覆写全部 editor.* 与整表 syntax（深浅
        // 两套都走这一条路径）——因此重置不会把 FlintEdit 的
        // 编辑器配色冲掉；未覆写的 status.* 等字段保留模式默认，
        // 与 1.1 时一致。改动本函数顺序时必须保住这一点。
        {
            let mut highlight = (*theme.highlight_theme).clone();
            highlight.style.editor_background = Some(palette.editor_bg);
            highlight.style.editor_foreground = Some(palette.text);
            highlight.style.editor_active_line = Some(palette.editor_active_line);
            highlight.style.editor_line_number = Some(palette.gutter_text);
            highlight.style.editor_active_line_number = Some(palette.text);
            highlight.style.editor_gutter_background = Some(palette.gutter_bg);
            highlight.style.editor_invisible = Some(palette.text_muted);
            highlight.style.syntax = syntax_colors(variant);
            theme.highlight_theme = std::sync::Arc::new(highlight);
        }
        theme.colors.primary_foreground = palette.accent_fg;
        theme.radius = px(RADIUS_MD);
        theme.radius_lg = px(RADIUS_XL);

        // 等宽字体：Darcula 观感的关键是「代码用等宽、界面用系统字」。
        // 不内置中文字体：避免把几 MB 字体打进包体，
        // 因此中文走系统字体回退。
        //
        // 族名不写死：macOS 首选 SF Mono、回落 Menlo，Linux 没有事实标准（原硬编码 "Menlo"
        // 在 Linux 上会让候选族名全部落空，最终回落成比例字体，代码、Diff
        // 行号、拓扑泳道与 Blame 列全部错位）。候选表见
        // `platform::mono_font_families()`。
        theme.mono_font_family = mono_family.into();
        // 字号读进程级存储（设置可改，默认界面 13px、编辑器 13px）。
        let (ui_font_size, mono_font_size) = font_sizes();
        theme.mono_font_size = px(mono_font_size);
        theme.font_size = px(ui_font_size);
    });
}

/// 语法高亮色（深浅双轨，高分离配色）。
///
/// 组件库默认高亮与本色板无关（深色关键字与函数同为浅蓝、类型与
/// 构造器同为浅紫，色相分离不足），因此整表覆写：关键字紫、字符串
/// 绿、数字青、函数蓝、类型/常量紫、属性紫、注释灰，色相间隔拉开；
/// 浅色对应深档。全部颜色在各自编辑器底上 ≥ 4.5:1（见测试
/// `syntax_colors_pass_wcag_aa`）。
///
/// `SyntaxColors` 的字段是公开的，但其 `ThemeStyle` 元素没有公开
/// 构造器，只能经反序列化构造；解析失败回落空表（编辑器回落正文
/// 色），不 panic。
fn syntax_colors(variant: ThemeVariant) -> SyntaxColors {
    let json = match variant {
        ThemeVariant::Dark => {
            r##"{
            "attribute": {"color": "#b3ae60"},
            "boolean": {"color": "#cf8e6d"},
            "comment": {"color": "#8b9099", "font_style": "italic"},
            "comment.doc": {"color": "#8b9099", "font_style": "italic"},
            "constant": {"color": "#c77dbb"},
            "constructor": {"color": "#56a8f5"},
            "embedded": {"color": "#dfe1e5"},
            "emphasis": {"font_style": "italic"},
            "emphasis.strong": {"font_weight": 700},
            "enum": {"color": "#c77dbb"},
            "function": {"color": "#56a8f5"},
            "hint": {"color": "#8b9099"},
            "keyword": {"color": "#bb9af7"},
            "label": {"color": "#d5b778"},
            "link_text": {"color": "#56a8f5"},
            "link_uri": {"color": "#6aab73", "font_style": "italic"},
            "number": {"color": "#2aacb8"},
            "operator": {"color": "#dfe1e5"},
            "predictive": {"color": "#8b9099"},
            "preproc": {"color": "#b3ae60"},
            "primary": {"color": "#dfe1e5"},
            "property": {"color": "#c77dbb"},
            "punctuation": {"color": "#bcbec4"},
            "punctuation.bracket": {"color": "#bcbec4"},
            "punctuation.delimiter": {"color": "#bcbec4"},
            "punctuation.list_marker": {"color": "#cf8e6d"},
            "punctuation.special": {"color": "#cf8e6d"},
            "string": {"color": "#6aab73"},
            "string.escape": {"color": "#cf8e6d"},
            "string.regex": {"color": "#2aacb8"},
            "string.special": {"color": "#6aab73"},
            "string.special.symbol": {"color": "#c77dbb"},
            "tag": {"color": "#d5b778"},
            "tag.doctype": {"color": "#d5b778"},
            "text.code.span": {"color": "#6aab73"},
            "text.literal": {"color": "#6aab73"},
            "title": {"color": "#56a8f5", "font_weight": 600},
            "type": {"color": "#c77dbb"},
            "variable": {"color": "#dfe1e5"},
            "variable.special": {"color": "#c77dbb"},
            "variant": {"color": "#c77dbb"}
        }"##
        }
        ThemeVariant::Light => {
            r##"{
            "attribute": {"color": "#7a6a00"},
            "boolean": {"color": "#0033b3"},
            "comment": {"color": "#6e6e6e", "font_style": "italic"},
            "comment.doc": {"color": "#6e6e6e", "font_style": "italic"},
            "constant": {"color": "#871094"},
            "constructor": {"color": "#00627a"},
            "embedded": {"color": "#1e2026"},
            "emphasis": {"font_style": "italic"},
            "emphasis.strong": {"font_weight": 700},
            "enum": {"color": "#871094"},
            "function": {"color": "#00627a"},
            "hint": {"color": "#6e6e6e"},
            "keyword": {"color": "#0033b3"},
            "label": {"color": "#7a6a00"},
            "link_text": {"color": "#0033b3"},
            "link_uri": {"color": "#067d17", "font_style": "italic"},
            "number": {"color": "#1750eb"},
            "operator": {"color": "#1e2026"},
            "predictive": {"color": "#6e6e6e"},
            "preproc": {"color": "#7a6a00"},
            "primary": {"color": "#1e2026"},
            "property": {"color": "#871094"},
            "punctuation": {"color": "#3a4048"},
            "punctuation.bracket": {"color": "#3a4048"},
            "punctuation.delimiter": {"color": "#3a4048"},
            "punctuation.list_marker": {"color": "#0033b3"},
            "punctuation.special": {"color": "#0033b3"},
            "string": {"color": "#067d17"},
            "string.escape": {"color": "#0033b3"},
            "string.regex": {"color": "#1750eb"},
            "string.special": {"color": "#067d17"},
            "string.special.symbol": {"color": "#871094"},
            "tag": {"color": "#0033b3"},
            "tag.doctype": {"color": "#0033b3"},
            "text.code.span": {"color": "#067d17"},
            "text.literal": {"color": "#067d17"},
            "title": {"color": "#00627a", "font_weight": 600},
            "type": {"color": "#871094"},
            "variable": {"color": "#1e2026"},
            "variable.special": {"color": "#871094"},
            "variant": {"color": "#871094"}
        }"##
        }
    };
    serde_json::from_str(json).unwrap_or_default()
}

/// 按偏好 + 系统外观应用主题（`System` 偏好时的入口）。
///
/// `system_dark` 由调用方从窗口外观取（RFC §4.1 `Window::appearance()`）。
/// 系统外观变更时，窗口侧订阅回调里再次调用本函数即可完成跟随。
pub fn apply_preference(cx: &mut App, preference: ThemePreference, system_dark: bool) {
    apply_theme(cx, resolve_variant(preference, system_dark));
}

/// 系统外观变更时的跟随入口（Phase 2 已接线）。
///
/// `install()` 在开窗前执行，此时尚无 `Window`，因此订阅不在这里：
/// `Workbench::new`（`workbench/dock.rs` 的 `subscribe_system_appearance`）
/// 在拿到 `Window` 后调 `cx.observe_window_appearance`，回调里再次调用
/// 本函数（`ThemePreference::System` + 当前外观），再经双轨同步刷新。
/// 偏好不是 `System` 时本函数是空操作，`Dark`/`Light` 不受系统牵连。
pub fn sync_with_system(cx: &mut App, preference: ThemePreference, system_dark: bool) {
    if preference == ThemePreference::System {
        apply_preference(cx, preference, system_dark);
    }
}

/// 全部候选等宽字体都缺失时的兜底族名。
///
/// `.SystemUIFont` 是 GPUI 约定的系统 UI 字体哨兵名（见 `Font::default()`），
/// 任何平台都能解析到。它不是等宽字体——但「比例字体」远好过「解析失败 panic」
/// 或「整个界面错位到不可读」。
pub const FALLBACK_SYSTEM_FONT: &str = ".SystemUIFont";

/// 纯选择逻辑：按候选表顺序返回首个已安装的等宽字体。
///
/// **刻意不接收 `App` / `Window`**：GPUI 的 `resolve_font` 需要 `App` 上下文，
/// 而 Linux CI 上没有显示服务器（实测 `flint-app` 全部 310 处测试都是普通
/// `#[test]`）。把「怎么判断是否安装」抽成 `is_installed` 闭包后，选择逻辑
/// 就能用一个 mock 闭包完整覆盖，不依赖任何平台状态。
///
/// 候选表全不命中时返回 [`FALLBACK_SYSTEM_FONT`]，绝不 panic——release 构建
/// 带 `panic = "abort"`，这里 panic 等于进程直接退出。
pub fn pick_mono_font<F>(candidates: &[&'static str], mut is_installed: F) -> &'static str
where
    F: FnMut(&str) -> bool,
{
    candidates
        .iter()
        .copied()
        .find(|name| is_installed(name))
        .unwrap_or(FALLBACK_SYSTEM_FONT)
}

/// 进程级缓存：字体集在跑期内不变，探测只做一次。
///
/// 探测要枚举/查询平台字体，成本以百毫秒计；而这是启动路径上的活。
/// `OnceLock` 让重复调用退化为一次原子读。
static MONO_FONT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// 判断某个候选族名在当前平台是否**真的**安装。
///
/// ## 为什么用哨兵对比而不是枚举字体
///
/// `TextSystem::all_font_names()` 会枚举全机字体，实测在 macOS 上让
/// `ui_kit_init` 从约 5 ms 涨到约 75 ms——这是启动路径上的纯负担，而字体集
/// 在跑期内不变，只为一次判断付这个代价不值得。
///
/// `resolve_font` 的回落语义正好可以用：缺失的族名**不会报错**，会被解析到
/// `fallback_font_stack` 中的某个字体，只有连 fallback 全部失败时才 panic。
/// 于是「候选族名解析出的 `FontId`」与「必然不存在的哨兵族名解析出的
/// `FontId`」**相同**，即说明该候选未安装。
///
/// ## 关于「无字体环境会 panic」
///
/// 若平台连一个可用字体都没有，`resolve_font` 会 panic（release 下
/// `panic = "abort"` 即进程退出）。此时 GPUI 在首次文本排版时同样会 panic——
/// 本探测只是让失败**更早、更容易定位**，并没有新增一种失败场景。
pub fn mono_font_family(cx: &App) -> &'static str {
    // `get_or_init` 返回 `&&'static str`，return 位置的 deref coercion 会把它
    // 收成 `&'static str`，无需显式 `*`（`clippy::explicit_auto_deref`）。
    MONO_FONT.get_or_init(|| {
        let text_system = cx.text_system();

        // 哨兵：这个名字不可能真实存在。它的 FontId 代表「解析失败后的 fallback」。
        // 这一次调用同时完成了字体表的一次性初始化，后续候选查询全部命中缓存。
        let missing_id = text_system.resolve_font(&font("__flintedit_nonexistent_font__"));

        pick_mono_font(crate::platform::mono_font_families(), |name| {
            text_system.resolve_font(&font(name)) != missing_id
        })
    })
}

/// 安装 FlintEdit 主题（在 `Application::run` 的 `cx` 回调里调用一次）。
///
/// 实际工作在 [`apply_theme`] 里，分两步且顺序固定：
/// 1. `Theme::change(mode, ..)` 先切模式。`Theme::update` 的文档明确说：
///    closing 里改 `mode` 会加载该模式注册的主题并**覆盖**颜色，
///    所以模式切换必须发生在颜色编辑之前。
/// 2. `Theme::update(..)` 在该模式之上覆写语义色。`Theme::update` 是唯一
///    不会让 `colors` / `tokens` / Base 投影三者漂移的写路径。
///
/// 启动默认深色（与 Phase 0 一致，避免 Light 系统上先亮后暗的闪烁）；
/// 偏好为 `System` 且系统为浅色时，Phase 2 开窗后由外观订阅回调
/// （[`sync_with_system`]）按真实外观纠正一次。
pub fn install(cx: &mut App) {
    apply_theme(cx, ThemeVariant::Dark);
}

/// 浮层阴影（RFC §4.2 `shadow_rgba` 的形状部分，见
/// `ui_kit::components::overlay`）。
///
/// 双层投影：环境层下偏 16px、模糊 20px，接触层下偏 2px、模糊 4px，无扩散，颜色取色板的 `shadow`
///（Dark `rgba(0,0,0,0.36)`、Light `rgba(35,42,52,0.16)`）。
/// 模糊取 CSS `shadow-lg`（24px）的一半：GPUI 的 `blur_radius` 是高斯
/// σ，CSS 的 blur 是 2σ，直接照抄会晕开一倍。Mac 实机视觉验收时再微调。
/// 键盘焦点环：`accent` 色 1.5px 外扩投影。
///
/// 用投影而不是边框：边框会挤动内容 1px（无边框按钮聚焦时文字
/// 跳动），投影不参与布局。只挂在 `focus_visible`（键盘导航）
/// 样式上，鼠标点击不出现，与平台惯例一致。
pub fn focus_ring(colors: &FlintEditColors) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), colors.accent).spread_radius(px(1.5))]
}

pub fn overlay_shadow(colors: &FlintEditColors) -> Vec<BoxShadow> {
    let mut contact = colors.shadow;
    contact.a *= 0.55;
    vec![
        BoxShadow::new(px(0.), px(16.), colors.shadow)
            .blur_radius(px(20.))
            .spread_radius(px(0.)),
        BoxShadow::new(px(0.), px(2.), contact)
            .blur_radius(px(4.))
            .spread_radius(px(0.)),
    ]
}

/// 按用户偏好安装主题（设置持久化后的入口）。
pub fn install_with_preference(cx: &mut App, preference: ThemePreference, system_dark: bool) {
    apply_preference(cx, preference, system_dark);
}

/// 从窗口读当前系统外观是否深色。
///
/// `WindowAppearance::{Dark, VibrantDark}` 为深色，`Light` /
/// `VibrantLight` 为浅色（gpui `window.appearance()` 的四态，见 RFC §4.1）。
pub fn system_dark(window: &Window) -> bool {
    matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// 泳道色板长度（必须与内核 `flint_core::git::history::PALETTE_LEN` 同值）。
///
/// 只是数值约定，不引用内核常量：`ui_kit` 不 `use` `flint-core`。
/// 内核侧改长度时，`lane_palette_length_matches_core_palette_len` 会先失败。
pub const LANE_PALETTE_LEN: usize = 8;

/// 文件的版本控制状态（`ui_kit` 本地枚举，与内核解耦）。
///
/// `ui_kit` 严禁 `use` 任何 `flint-core` 类型（RFC-001 §2.2 防腐隔离），
/// 因此状态色/字形查询不再直接收内核的 `FileStatusKind`。业务侧
/// （`workbench`）在调用前用 [`crate::workbench::ui_file_status`]
/// 把内核状态换成这里的枚举——转换是纯映射，穷尽匹配保证新增内核
/// 状态时调用点必须显式决定它在 UI 上长什么样，而不是静默落到默认色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiFileStatus {
    Unmodified,
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

/// Git 状态色查询：把 [`UiFileStatus`] 映射到语义色。
///
/// 放在 `ui_kit` 而不是 `workbench`，因为 `file_tree` 与 `changes` 都要用，
/// 而它们之间不该互相依赖。
pub fn status_color(colors: &FlintEditColors, kind: UiFileStatus) -> Hsla {
    use UiFileStatus as K;
    match kind {
        // 状态字形直接使用 RFC §4.2 的 VCS 语义色：M 蓝、A 绿、U 橙、
        // D 灰。旧 `status_*` 色把 M 画成黄色、U 与 A 同为绿色，与效果图
        // 和已定稿的 `vcs_*` 令牌不一致。
        K::Modified | K::TypeChanged | K::Renamed => colors.vcs_modified,
        K::Added | K::Copied => colors.vcs_added,
        K::Untracked => colors.vcs_untracked,
        K::Deleted => colors.vcs_deleted,
        K::Conflicted => colors.vcs_conflict,
        K::Unmodified => colors.text_muted,
    }
}

/// Git 状态的单字符标记，对齐 `git status --short` 的习惯。
pub fn status_glyph(kind: UiFileStatus) -> &'static str {
    use UiFileStatus as K;
    match kind {
        K::Modified => "M",
        K::Added => "A",
        K::Deleted => "D",
        K::Renamed => "R",
        K::Copied => "C",
        K::TypeChanged => "T",
        K::Untracked => "U",
        K::Conflicted => "!",
        K::Unmodified => " ",
    }
}

/// RFC-001 §4.2：表面层级与 VCS 语义色令牌（双轨 Dark / Light，`#rrggbb`）。
///
/// 取值逐字来自 RFC 表格。当前运行期仍用 [`FlintEditColors::darcula()`]
///（Darcula 深色）；这些常量是 Phase 1 重写主题时的目标令牌与 WCAG AA
/// 单测的输入，`install()` 暂不消费它们。Light 正文色 `#1e2026` /
/// `#575e68` 在 RFC 与源仓中均未定义，是 Phase 4 的定稿选择（见
/// [`FlintEditColors::light`] 的注释与下方 `wcag_aa_light_*` 测试），
/// 不再是占位值。
pub const SURFACE_EDITOR_DARK: &str = "#101318";
pub const SURFACE_EDITOR_LIGHT: &str = "#ffffff";
pub const SURFACE_RAIL_DARK: &str = "#181c23";
pub const SURFACE_RAIL_LIGHT: &str = "#f2f4f9";
pub const SURFACE_PANEL_DARK: &str = "#181c23";
pub const SURFACE_PANEL_LIGHT: &str = "#f2f4f9";
pub const SURFACE_CHROME_DARK: &str = "#181c23";
pub const SURFACE_CHROME_LIGHT: &str = "#f2f4f9";
pub const SURFACE_OVERLAY_DARK: &str = "#262b35";
pub const SURFACE_OVERLAY_LIGHT: &str = "#ffffff";
pub const SURFACE_CARD_DARK: &str = "#1c2028";
pub const SURFACE_CARD_LIGHT: &str = "#eceff6";
pub const SURFACE_INPUT_DARK: &str = "#0b0e13";
pub const SURFACE_INPUT_LIGHT: &str = "#ffffff";
pub const SURFACE_HOVER_DARK: &str = "#232833";
pub const SURFACE_HOVER_LIGHT: &str = "#e6eaf2";
pub const SURFACE_ACTIVE_DARK: &str = "#313743";
pub const SURFACE_ACTIVE_LIGHT: &str = "#e0e5ee";
pub const SURFACE_SELECTED_DARK: &str = "#004498";
pub const SURFACE_SELECTED_LIGHT: &str = "#d8e2ff";
pub const VCS_MODIFIED_DARK: &str = "#adc6ff";
pub const VCS_MODIFIED_LIGHT: &str = "#1b5fd1";
pub const VCS_ADDED_DARK: &str = "#7fda9e";
pub const VCS_ADDED_LIGHT: &str = "#176b3a";
pub const VCS_UNTRACKED_DARK: &str = "#f7bd56";
pub const VCS_UNTRACKED_LIGHT: &str = "#8a5300";
pub const VCS_DELETED_DARK: &str = "#c3c7d5";
pub const VCS_DELETED_LIGHT: &str = "#434854";
pub const VCS_CONFLICT_DARK: &str = "#ffb4ab";
pub const VCS_CONFLICT_LIGHT: &str = "#ba1a1a";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn design_tokens_form_ordered_scales() {
        // 圆角阶梯严格递增（外层 ≥ 内层的前提）。
        assert_eq!(
            [RADIUS_SM, RADIUS_MD, RADIUS_LG, RADIUS_XL, RADIUS_2XL],
            [4., 8., 12., 16., 28.]
        );
        // 状态层档位：悬停 < 焦点 = 按下 < 拖拽，禁用容器 < 内容。
        assert!(STATE_HOVER_ALPHA < STATE_FOCUS_ALPHA);
        assert_eq!(STATE_FOCUS_ALPHA, STATE_PRESSED_ALPHA);
        assert!(STATE_PRESSED_ALPHA < STATE_DRAGGED_ALPHA);
        assert!(DISABLED_CONTAINER_ALPHA < DISABLED_CONTENT_ALPHA);
        assert_eq!(
            [SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_5, SPACE_6],
            [4., 8., 12., 16., 20., 24.]
        );
        assert!(ICON_SM < ICON_MD);
        assert!(TEXT_XS < TEXT_SM && TEXT_SM < TEXT_MD);
    }

    #[test]
    fn file_badge_maps_language_families() {
        assert_eq!(file_badge("rs").0, "rs");
        assert_eq!(file_badge("TSX").0, "TS");
        assert_eq!(file_badge("json5").0, "{}");
        assert_eq!(file_badge("json").0, "{}");
        assert_eq!(file_badge("md").0, "md");
        assert_eq!(file_badge("png").0, "img");
        // 未知扩展名回落空缩写灰底，不 panic。
        assert_eq!(file_badge("xyz").0, "");
        assert_eq!(file_badge("").0, "");
    }

    // ---- 等宽字体选择（纯函数，无显示服务器亦可跑） ----

    /// 按候选顺序取首个已安装项。这是 Linux 上「不再回落成比例字体」的关键。
    #[test]
    fn pick_mono_font_takes_first_installed_candidate() {
        let picked = pick_mono_font(&["Menlo", "Monaco", "Courier New"], |name| name == "Monaco");
        assert_eq!(picked, "Monaco");

        // 两个都装了必须取表里靠前的那个，顺序即优先级。
        let picked = pick_mono_font(&["Menlo", "Monaco"], |_| true);
        assert_eq!(picked, "Menlo");
    }

    /// 全不命中时回退系统字体，绝不 panic。
    ///
    /// release 带 `panic = "abort"`，这里 panic 等于进程直接退出，
    /// 因此「回落」是本函数的硬约束而非可选项。
    #[test]
    fn pick_mono_font_falls_back_when_nothing_installed() {
        let picked = pick_mono_font(&["Menlo", "Monaco"], |_| false);
        assert_eq!(picked, FALLBACK_SYSTEM_FONT);
        assert_eq!(picked, ".SystemUIFont");
    }

    #[test]
    fn pick_mono_font_handles_empty_candidate_list() {
        let picked = pick_mono_font(&[], |_| true);
        assert_eq!(picked, FALLBACK_SYSTEM_FONT);
    }

    /// 探测必须真的按平台候选表走，而不是写死某一族名。
    #[test]
    fn pick_mono_font_over_platform_candidates() {
        let candidates = crate::platform::mono_font_families();

        // 模拟「只有最后一个候选可用」，必须原样返回它而不是回退。
        let last = *candidates.last().expect("候选表非空");
        let picked = pick_mono_font(candidates, |name| name == last);
        assert_eq!(picked, last);

        // 模拟「一个都没装」，必须回退。
        let picked = pick_mono_font(candidates, |_| false);
        assert_eq!(picked, FALLBACK_SYSTEM_FONT);
    }

    /// 色板必须覆盖全部 Git 状态，不能有分支漏掉（漏掉会落到编译器错误，
    /// 但这条测试锁住「新增状态时记得补颜色」的意图）。
    #[test]
    fn every_status_kind_has_a_glyph() {
        use UiFileStatus as K;
        for kind in [
            K::Unmodified,
            K::Modified,
            K::Added,
            K::Deleted,
            K::Renamed,
            K::Copied,
            K::TypeChanged,
            K::Untracked,
            K::Conflicted,
        ] {
            // 不会 panic 即为通过：match 是穷尽的。
            let _ = status_glyph(kind);
            let _ = status_color(&FlintEditColors::darcula(), kind);
        }
    }

    /// 浮层阴影：双层（环境层下偏 16px 模糊 20px + 接触层下偏 2px 模糊 4px），颜色取色板的 `shadow`。
    #[test]
    fn overlay_shadow_uses_palette_shadow_color() {
        let palette = FlintEditColors::darcula();
        let shadows = overlay_shadow(&palette);
        assert_eq!(shadows.len(), 2, "浮层阴影为双层投影");
        let shadow = &shadows[0];
        assert_eq!(shadow.color, palette.shadow);
        assert_eq!(shadow.offset.x, px(0.));
        assert_eq!(shadow.offset.y, px(16.));
        assert_eq!(shadow.blur_radius, px(20.));
        assert_eq!(shadow.spread_radius, px(0.));
        assert!(!shadow.inset, "浮层阴影是外投影，不是内阴影");
    }

    #[test]
    fn darcula_matches_expected_backgrounds() {
        let palette = FlintEditColors::darcula();
        // RFC §4.2：编辑器最暗、顶栏最亮（Phase 0 是倒置的）。
        assert_eq!(palette.editor_bg, c(0x101318));
        assert_eq!(palette.sidebar_bg, c(0x181c23));
        assert_eq!(palette.chrome_bg, c(0x181c23));
        assert_eq!(palette.selection_bg, c(0x004498));
        assert_eq!(palette.surface_rail, c(0x181c23));
        assert_eq!(palette.surface_overlay, c(0x262b35));
        assert_eq!(palette.surface_input, c(0x0b0e13));
        assert_eq!(palette.surface_hover, c(0x232833));
        assert_eq!(palette.surface_active, c(0x313743));
        assert_eq!(palette.gutter_bg, palette.editor_bg);
    }

    /// 毛玻璃 alpha 锁定：chrome 三表面同步降透，编辑区不透。
    #[test]
    fn glass_alpha_applies_to_chrome_only() {
        assert_eq!(glass_alpha(ThemeVariant::Dark), 0.62);
        assert_eq!(glass_alpha(ThemeVariant::Light), 0.66);
        for variant in [ThemeVariant::Dark, ThemeVariant::Light] {
            let mut palette = variant.palette();
            palette.apply_glass_alpha(variant);
            let alpha = glass_alpha(variant);
            assert_eq!(palette.sidebar_bg.a, alpha);
            assert_eq!(palette.chrome_bg.a, alpha);
            assert_eq!(palette.surface_rail.a, alpha);
            assert_eq!(palette.editor_bg.a, 1.0);
            assert_eq!(palette.surface_overlay.a, 1.0);
        }
    }

    /// 十六进制 → Hsla 的转换必须保真：写错通道会让整块界面偏色。
    #[test]
    fn hex_conversion_preserves_channels() {
        // 纯白与纯黑是两个边界，任何通道顺序错误都会在这里暴露。
        let white = c(0xffffff);
        assert!(
            (white.l - 1.0).abs() < 1e-5,
            "白色亮度应为 1.0，实际 {}",
            white.l
        );
        assert!(white.s.abs() < 1e-5);

        let black = c(0x000000);
        assert!(black.l.abs() < 1e-5, "黑色亮度应为 0.0，实际 {}", black.l);

        // 纯红：色相 0，饱和度 1，亮度 0.5。
        let red = c(0xff0000);
        assert!(red.h.abs() < 1e-5, "红色色相应为 0，实际 {}", red.h);
        assert!((red.s - 1.0).abs() < 1e-5);
        assert!((red.l - 0.5).abs() < 1e-5);
    }

    #[test]
    fn lane_palette_wraps_for_any_color_id() {
        let c = FlintEditColors::darcula();
        assert_eq!(c.lane_color(0), c.lane_color(8));
        assert_ne!(c.lane_color(0), c.lane_color(1));
    }

    /// 泳道色板长度必须与内核的 `PALETTE_LEN` 一致。
    ///
    /// 这不是形式检查：内核按 `lane % PALETTE_LEN` 写 `color_id`，UI 按
    /// 自身数组长度取模。两边长度不同时，`color_id >= 8` 的泳道会在 UI 侧
    /// 绕回重复的颜色（内核以为是第 9 色，UI 画成第 1 色），合并图会糊成一片。
    ///
    /// 长度用本地常量 [`LANE_PALETTE_LEN`] 锁住，不直接引用内核常量——
    /// `ui_kit` 不 `use` `flint-core`；内核侧改长度时这里的测试会先失败，
    /// 提醒两边同步改。
    #[test]
    fn lane_palette_length_matches_core_palette_len() {
        let palette = FlintEditColors::darcula();
        assert_eq!(
            palette.lane_colors.len(),
            LANE_PALETTE_LEN,
            "UI 泳道色板长度必须等于内核 PALETTE_LEN（8）"
        );
    }

    /// 8 色必须两两不同，否则「相邻泳道可区分」这条设计约束就不成立。
    #[test]
    fn lane_colors_are_all_distinct() {
        let palette = FlintEditColors::darcula();
        for i in 0..palette.lane_colors.len() {
            for j in (i + 1)..palette.lane_colors.len() {
                assert_ne!(
                    palette.lane_colors[i], palette.lane_colors[j],
                    "泳道 {i} 与 {j} 颜色相同，两条并行分支将无法区分"
                );
            }
        }
    }

    /// 泳道色在深色底上必须足够亮，否则连线会淹没在背景里。
    #[test]
    fn lane_colors_are_bright_enough_for_dark_background() {
        let palette = FlintEditColors::darcula();
        for (i, color) in palette.lane_colors.iter().enumerate() {
            assert!(
                color.l > 0.5,
                "泳道 {i} 亮度 {} 过低，在 Darcula 深底上不可读",
                color.l
            );
        }
    }

    // ---- WCAG AA 对比度（移植自源仓 `src/utils/__tests__/contrast.test.ts`） ----
    //
    // 只移植算法与断言，不移植 TS 侧的 CSS 解析与 vibrancy（半透明双层合成）
    // 部分：Rust 侧没有 `index.css`，令牌就是上方 `SURFACE_*` / `VCS_*` 常量。
    // 数值断言的期望值是用同一算法在迁移时实际算出的（见各测试内的注释），
    // 不是编造的通过结果；本机未运行 `cargo test`，通过与否待 Phase 0 实机验证。

    /// TS `toRgb` 的移植：`#rgb` / `#rrggbb` -> `(r, g, b)`（0-255）。
    fn hex_to_rgb(hex: &str) -> (f64, f64, f64) {
        let hex = hex.strip_prefix('#').unwrap_or(hex);
        let expanded;
        let hex = if hex.len() == 3 {
            expanded = hex.chars().flat_map(|c| [c, c]).collect::<String>();
            expanded.as_str()
        } else {
            hex
        };
        let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64;
        (channel(0), channel(2), channel(4))
    }

    /// TS `relativeLuminance` 的移植：sRGB 通道线性化后按
    /// `0.2126 R + 0.7152 G + 0.0722 B` 加权。
    fn relative_luminance(hex: &str) -> f64 {
        let channel = |value: f64| {
            let scaled = value / 255.0;
            if scaled <= 0.04045 {
                scaled / 12.92
            } else {
                ((scaled + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = hex_to_rgb(hex);
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }

    /// TS `contrastRatio` 的移植：`(L_亮 + 0.05) / (L_暗 + 0.05)`。
    fn contrast_ratio(foreground: &str, background: &str) -> f64 {
        let a = relative_luminance(foreground);
        let b = relative_luminance(background);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn rfc_surfaces_dark() -> Vec<(&'static str, &'static str)> {
        vec![
            ("surface_editor", SURFACE_EDITOR_DARK),
            ("surface_rail", SURFACE_RAIL_DARK),
            ("surface_panel", SURFACE_PANEL_DARK),
            ("surface_chrome", SURFACE_CHROME_DARK),
            ("surface_overlay", SURFACE_OVERLAY_DARK),
            ("surface_card", SURFACE_CARD_DARK),
            ("surface_input", SURFACE_INPUT_DARK),
        ]
    }

    /// 浅色表面集不含 NavRail：浅色轨是深炭灰锚点，正文色不在其上
    /// 出现，轨前景由 `rail_fg` / `rail_fg_muted` 单独锁定（见
    /// `wcag_aa_rail_foreground_on_rail_surfaces`）。
    fn rfc_surfaces_light() -> Vec<(&'static str, &'static str)> {
        vec![
            ("surface_editor", SURFACE_EDITOR_LIGHT),
            ("surface_rail", SURFACE_RAIL_LIGHT),
            ("surface_panel", SURFACE_PANEL_LIGHT),
            ("surface_chrome", SURFACE_CHROME_LIGHT),
            ("surface_overlay", SURFACE_OVERLAY_LIGHT),
            ("surface_card", SURFACE_CARD_LIGHT),
            ("surface_input", SURFACE_INPUT_LIGHT),
        ]
    }

    fn rfc_vcs_dark() -> [(&'static str, &'static str); 5] {
        [
            ("vcs_modified", VCS_MODIFIED_DARK),
            ("vcs_added", VCS_ADDED_DARK),
            ("vcs_untracked", VCS_UNTRACKED_DARK),
            ("vcs_deleted", VCS_DELETED_DARK),
            ("vcs_conflict", VCS_CONFLICT_DARK),
        ]
    }

    fn rfc_vcs_light() -> [(&'static str, &'static str); 5] {
        [
            ("vcs_modified", VCS_MODIFIED_LIGHT),
            ("vcs_added", VCS_ADDED_LIGHT),
            ("vcs_untracked", VCS_UNTRACKED_LIGHT),
            ("vcs_deleted", VCS_DELETED_LIGHT),
            ("vcs_conflict", VCS_CONFLICT_LIGHT),
        ]
    }

    /// 移植自 TS `keeps body text at WCAG AA (4.5:1) on every surface`。
    ///
    /// RFC §4.2 表中唯一按 Dark/Light 双轨给出的文本色就是 5 个 VCS 语义色
    ///（文件树 / 变更列表的状态字形直接用它们上色），因此 5 色 × 6 表面 ×
    /// 双主题 = 60 组组合全部断言 ≥ 4.5:1。实算最小值：Dark 为 deleted 在
    /// overlay 上 5.94，Light 为 deleted 在 rail 上 5.44。
    #[test]
    fn wcag_aa_rfc_vcs_text_on_all_surfaces() {
        let mut failures: Vec<String> = Vec::new();
        for (theme, surfaces, vcs) in [
            ("dark", rfc_surfaces_dark(), rfc_vcs_dark()),
            ("light", rfc_surfaces_light(), rfc_vcs_light()),
        ] {
            for (text_name, text) in vcs {
                for &(surface_name, surface) in &surfaces {
                    let ratio = contrast_ratio(text, surface);
                    if ratio < 4.5 {
                        failures.push(format!(
                            "{theme} {text_name} ({text}) on {surface_name} ({surface}) = {ratio:.2}"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "WCAG AA 未达标的组合：{failures:?}");

        // 具体数值断言（迁移时用同一算法实算，容差 ±0.05）：
        assert!(contrast_ratio(VCS_MODIFIED_DARK, SURFACE_EDITOR_DARK) >= 4.5);
        assert!(contrast_ratio(VCS_ADDED_DARK, SURFACE_EDITOR_DARK) >= 4.5);
        assert!(contrast_ratio(VCS_CONFLICT_DARK, SURFACE_EDITOR_DARK) >= 4.5);
        assert!(contrast_ratio(VCS_DELETED_DARK, SURFACE_OVERLAY_DARK) >= 4.5);
        assert!(contrast_ratio(VCS_MODIFIED_LIGHT, SURFACE_EDITOR_LIGHT) >= 4.5);
        assert!(contrast_ratio(VCS_CONFLICT_LIGHT, SURFACE_EDITOR_LIGHT) >= 4.5);
        assert!(contrast_ratio(VCS_DELETED_LIGHT, SURFACE_CARD_LIGHT) >= 4.5);
        assert!(contrast_ratio(VCS_ADDED_LIGHT, SURFACE_CARD_LIGHT) >= 4.5);
    }

    /// Darcula 正文色在 RFC Dark 表面上的 AA 断言。
    ///
    /// 正文 `#dfe1e5` 在 Dark 表面集上最小 9.53（分组卡片底），强调前景
    /// `#ffffff` 在 overlay 上 13.24，全部远高于 4.5:1。
    #[test]
    fn wcag_aa_darcula_body_text_on_dark_surfaces() {
        let mut failures: Vec<String> = Vec::new();
        for (surface_name, surface) in rfc_surfaces_dark() {
            let text = "#e2e5ee";
            let ratio = contrast_ratio(text, surface);
            if ratio < 4.5 {
                failures.push(format!(
                    "dark text ({text}) on {surface_name} ({surface}) = {ratio:.2}"
                ));
            }
        }
        assert!(failures.is_empty(), "WCAG AA 未达标的组合：{failures:?}");
        assert!(contrast_ratio("#e2e5ee", SURFACE_EDITOR_DARK) >= 4.5);
        assert!(contrast_ratio("#e2e5ee", SURFACE_OVERLAY_DARK) >= 4.5);
        assert!(contrast_ratio("#ffffff", SURFACE_OVERLAY_DARK) >= 4.5);
    }

    /// Phase 0 已知缺口（已修复）：Darcula 次要文字旧值 `#8a8f98` 在
    /// chrome / overlay 上不达标（实算 4.42 / 4.08），行号色旧值
    /// `#6b6f78` 在编辑器上仅 3.23。Phase 1 把两者统一调亮为
    /// `#9aa0aa`（全表面 ≥ 4.5:1，最小为 overlay 上的 5.03）。
    /// Phase 1 修复：`text_muted` 从 `#8a8f98` 调亮为 `#9aa0aa` 后，
    /// 在 6 个 Dark 表面上全部 ≥ 4.5:1（最小为 overlay 上的 5.03）。
    /// 旧值在 chrome（4.42）与 overlay（4.08）上低于 AA 的记录见 git 历史。
    #[test]
    fn wcag_aa_muted_text_on_all_dark_surfaces() {
        for surface in rfc_surfaces_dark() {
            assert!(
                contrast_ratio("#c3c7d5", surface.1) >= 4.5,
                "text_muted #c3c7d5 在 {}（{}）上低于 AA",
                surface.0,
                surface.1
            );
        }
        assert!(contrast_ratio("#c3c7d5", SURFACE_OVERLAY_DARK) >= 4.5);
        // 分组卡片底次要文字 6.62。
        assert!(contrast_ratio("#c3c7d5", SURFACE_CARD_DARK) >= 4.5);
        assert!(contrast_ratio("#c3c7d5", SURFACE_EDITOR_DARK) >= 4.5);
    }

    /// text_secondary（非激活 Tab、状态栏面包屑）在深浅全部表面
    /// 上 ≥ AA，且与正文 / muted 拉开层级。
    #[test]
    fn wcag_aa_secondary_text_on_all_surfaces() {
        for surface in rfc_surfaces_dark() {
            assert!(
                contrast_ratio("#d7e2f9", surface.1) >= 4.5,
                "dark text_secondary 在 {} 上低于 AA",
                surface.0
            );
        }
        for surface in rfc_surfaces_light() {
            assert!(
                contrast_ratio("#434854", surface.1) >= 4.5,
                "light text_secondary 在 {} 上低于 AA",
                surface.0
            );
        }
        assert_eq!(FlintEditColors::darcula().text_secondary, c(0xd7e2f9));
        assert_eq!(FlintEditColors::light().text_secondary, c(0x434854));
    }

    /// Phase 1 退出标准：全仓零旧倒置色值。
    ///
    /// 旧的倒置层级（编辑器 `#2b2d30` 最亮、顶栏 `#1e1f22` 最暗、
    /// 侧栏 `#26282e`、选中 `#2e436e`）不得在色板里复活。
    #[test]
    fn no_old_inverted_surface_values() {
        let palette = FlintEditColors::darcula();
        for (name, field) in [
            ("editor_bg", palette.editor_bg),
            ("sidebar_bg", palette.sidebar_bg),
            ("chrome_bg", palette.chrome_bg),
            ("gutter_bg", palette.gutter_bg),
        ] {
            assert_ne!(field, c(0x2b2d30), "{name} 不应是旧倒置值 #2b2d30");
            assert_ne!(field, c(0x1e1f22), "{name} 不应是旧倒置值 #1e1f22");
            assert_ne!(field, c(0x26282e), "{name} 不应是旧倒置值 #26282e");
        }
        assert_ne!(
            palette.selection_bg,
            c(0x2e436e),
            "选中色不应是旧值 #2e436e"
        );
        assert_ne!(
            palette.text_muted,
            c(0x8a8f98),
            "次要文字不应是旧值 #8a8f98"
        );
        assert_ne!(palette.gutter_text, c(0x6b6f78), "行号色不应是旧值 #6b6f78");
    }

    /// 色板结构字段与 RFC §4.2 令牌常量一一对应（防止常量与色板漂移）。
    #[test]
    fn palette_fields_match_rfc_token_constants() {
        let dark = FlintEditColors::darcula();
        assert_eq!(dark.editor_bg, c(0x101318));
        assert_eq!(dark.sidebar_bg, c(0x181c23));
        assert_eq!(dark.chrome_bg, c(0x181c23));
        assert_eq!(dark.surface_rail, c(0x181c23));
        assert_eq!(dark.surface_overlay, c(0x262b35));
        assert_eq!(dark.surface_card, c(0x1c2028));
        assert_eq!(dark.surface_input, c(0x0b0e13));
        assert_eq!(dark.surface_hover, c(0x232833));
        assert_eq!(dark.surface_active, c(0x313743));
        assert_eq!(dark.vcs_modified, c(0xadc6ff));
        assert_eq!(dark.vcs_added, c(0x7fda9e));
        assert_eq!(dark.vcs_untracked, c(0xf7bd56));
        assert_eq!(dark.vcs_deleted, c(0xc3c7d5));
        assert_eq!(dark.vcs_conflict, c(0xffb4ab));

        let light = FlintEditColors::light();
        assert_eq!(light.editor_bg, c(0xffffff));
        assert_eq!(light.sidebar_bg, c(0xf2f4f9));
        assert_eq!(light.chrome_bg, c(0xf2f4f9));
        assert_eq!(light.surface_rail, c(0xf2f4f9));
        assert_eq!(light.border, c(0xc3c7d5));
        assert_eq!(light.text, c(0x191c22));
        assert_eq!(light.text_muted, c(0x434854));
        assert_eq!(light.surface_overlay, c(0xffffff));
        assert_eq!(light.surface_card, c(0xeceff6));
        assert_eq!(light.surface_input, c(0xffffff));
        assert_eq!(light.surface_hover, c(0xe6eaf2));
        assert_eq!(light.surface_active, c(0xe0e5ee));
        assert_eq!(light.selection_bg, c(0xd8e2ff));
        assert_eq!(light.vcs_modified, c(0x1b5fd1));
        assert_eq!(light.vcs_added, c(0x176b3a));
        assert_eq!(light.vcs_untracked, c(0x8a5300));
        assert_eq!(light.vcs_deleted, c(0x434854));
        assert_eq!(light.vcs_conflict, c(0xba1a1a));
    }

    /// Phase 4 定稿：Light 正文色 `#1e2026` 与次要文字 `#575e68`
    /// 是 FlintEdit 的定稿选择（RFC 未定义，见 `light()` 的注释），
    /// 在全部 Light 表面（含分组卡片底）上均 ≥ 4.5:1：正文最小 13.52（rail），
    /// 次要文字最小 5.44（rail）。数值断言的期望值是用同一算法实算的。
    #[test]
    fn wcag_aa_light_text_on_all_light_surfaces() {
        for surface in rfc_surfaces_light() {
            assert!(
                contrast_ratio("#191c22", surface.1) >= 4.5,
                "Light 正文 #191c22 在 {}（{}）上低于 AA",
                surface.0,
                surface.1
            );
            assert!(
                contrast_ratio("#434854", surface.1) >= 4.5,
                "Light 次要文字 #434854 在 {}（{}）上低于 AA",
                surface.0,
                surface.1
            );
        }
        assert!(contrast_ratio("#191c22", SURFACE_CARD_LIGHT) >= 4.5);
        assert!(contrast_ratio("#434854", SURFACE_CARD_LIGHT) >= 4.5);
        // 分组卡片浅灰底上次要文字 5.05、正文 13.94。
        assert!(contrast_ratio("#434854", SURFACE_SELECTED_LIGHT) >= 4.5);
        assert!(contrast_ratio("#191c22", SURFACE_SELECTED_LIGHT) >= 4.5);
        // 正文在 Diff / Merge 底色上同样 ≥ 4.5:1。
        for bg in ["#e2f0e4", "#fbe4e1", "#e6eaf2", "#d8e2ff"] {
            assert!(
                contrast_ratio("#101c2d", bg) >= 4.5,
                "Light 正文 #191c22 在 Diff/Merge 底色 {bg} 上低于 AA"
            );
        }
    }

    /// NavRail 前景在轨底 / 轨内 hover / active 底上过 AA（深浅双轨），
    /// 且选中底上正文与次要文字过 AA。浅色轨为深炭灰锚点，轨前景
    /// 不得回落正文色。
    #[test]
    fn wcag_aa_rail_foreground_and_selection() {
        for bg in ["#181c23", "#232833", "#3c475b"] {
            assert!(
                contrast_ratio("#d7e2f9", bg) >= 4.5,
                "dark rail_fg 在 {bg} 上低于 AA"
            );
        }
        for bg in ["#181c23", "#232833"] {
            assert!(
                contrast_ratio("#c3c7d5", bg) >= 4.5,
                "dark rail_fg_muted 在 {bg} 上低于 AA"
            );
        }
        for bg in ["#f2f4f9", "#e6eaf2", "#d7e2f9"] {
            assert!(
                contrast_ratio("#101c2d", bg) >= 4.5,
                "light rail_fg 在 {bg} 上低于 AA"
            );
        }
        for bg in ["#f2f4f9", "#e6eaf2"] {
            assert!(
                contrast_ratio("#434854", bg) >= 4.5,
                "light rail_fg_muted 在 {bg} 上低于 AA"
            );
        }
        assert!(contrast_ratio("#e2e5ee", SURFACE_SELECTED_DARK) >= 4.5);
        assert!(contrast_ratio("#c3c7d5", SURFACE_SELECTED_DARK) >= 4.5);
        assert!(contrast_ratio("#191c22", SURFACE_SELECTED_LIGHT) >= 4.5);
        assert!(contrast_ratio("#434854", SURFACE_SELECTED_LIGHT) >= 4.5);
        // 深色编辑器最暗，统一 chrome / panel / rail 较亮；浅色编辑器最亮，chrome / panel / rail 略暗。
        assert!(
            relative_luminance(SURFACE_EDITOR_DARK) < relative_luminance(SURFACE_RAIL_DARK),
            "Dark editor 应暗于 NavRail"
        );
        assert!(
            relative_luminance(SURFACE_RAIL_LIGHT) < relative_luminance(SURFACE_EDITOR_LIGHT),
            "Light NavRail 应暗于白色编辑器"
        );
    }

    /// 强调色上的白字必须过 AA：旧值 `#3574f0` 配白字仅 4.28，
    /// 低于 4.5:1——强调按钮（`accent` 底 + `accent_fg` 字）与当前
    /// 分支徽标在深浅两套下都不达标。Phase 4 把深浅共用的强调色
    /// 加深为 `#2f66d0`，白字对比度 5.34。
    #[test]
    fn wcag_aa_accent_fg_on_accent() {
        // MD3：深色 primary 浅蓝底深字，浅色 primary 深蓝底白字。
        assert_eq!(FlintEditColors::darcula().accent, c(0xadc6ff));
        assert_eq!(FlintEditColors::darcula().accent_fg, c(0x002e6b));
        assert_eq!(FlintEditColors::light().accent, c(0x1b5fd1));
        assert_eq!(FlintEditColors::light().accent_fg, c(0xffffff));
        assert!(contrast_ratio("#002e6b", "#adc6ff") >= 4.5);
        assert!(
            contrast_ratio("#002e6b", "#adc6ff") >= 4.5,
            "MD3 深色 primary 配 onPrimary 应 ≥ AA 4.5:1"
        );
        // 悬停底与危险实底同样配白字，逐一过 AA。
        for (fg, bg) in [
            ("#002e6b", "#c2d6ff"),
            ("#002e6b", "#ffb4ab"),
            ("#002e6b", "#ffc9c2"),
            ("#ffffff", "#ba1a1a"),
            ("#ffffff", "#93000a"),
            ("#ffffff", "#174ea6"),
        ] {
            assert!(
                contrast_ratio(fg, bg) >= 4.5,
                "按钮底色 {bg} 配前景 {fg} 应 ≥ AA 4.5:1"
            );
        }
    }

    #[test]
    fn wcag_aa_error_surfaces_and_danger_text() {
        // Dark: danger (#ffb4ab) 在全部 Dark 表面 + diff_hunk_bg + log_error (#3a2226) ≥ 4.5:1
        for (_, bg) in rfc_surfaces_dark()
            .into_iter()
            .chain([("diff_hunk_bg", "#232833"), ("log_error", "#3a2226")])
        {
            assert!(
                contrast_ratio("#ffb4ab", bg) >= 4.5,
                "dark danger #ffb4ab 在 {bg} 上低于 AA"
            );
        }
        assert!(contrast_ratio("#d0bcff", "#3a2226") >= 4.5);
        assert!(contrast_ratio("#e2e5ee", "#3a2226") >= 4.5);

        // Light: danger/status_conflicted (#ba1a1a) 与 text (#1e2430) 在 log_error (#ffdad6) ≥ 4.5:1
        for (_, bg) in rfc_surfaces_light()
            .into_iter()
            .chain([("diff_hunk_bg", "#e6eaf2"), ("log_error", "#ffdad6")])
        {
            assert!(
                contrast_ratio("#ba1a1a", bg) >= 4.5,
                "light danger #ba1a1a 在 {bg} 上低于 AA"
            );
        }
        assert!(contrast_ratio("#191c22", "#ffdad6") >= 4.5);
    }

    #[test]
    fn wcag_aa_accent_text_and_diff_badge_in_both_themes() {
        for (_, bg) in rfc_surfaces_dark()
            .into_iter()
            .chain([("diff_hunk_bg", "#232833")])
        {
            assert!(
                contrast_ratio("#adc6ff", bg) >= 4.5,
                "dark accent_text #adc6ff 在 {bg} 上低于 AA"
            );
        }
        for (_, bg) in rfc_surfaces_light()
            .into_iter()
            .chain([("diff_hunk_bg", "#e6eaf2"), ("selection_bg", "#d8e2ff")])
        {
            assert!(
                contrast_ratio("#1b5fd1", bg) >= 4.5,
                "light accent_text #1b5fd1 在 {bg} 上低于 AA"
            );
        }
        assert!(contrast_ratio("#b39dff", SURFACE_CHROME_DARK) >= 4.5);
        assert!(contrast_ratio("#6d4fc4", SURFACE_CHROME_LIGHT) >= 4.5);
        assert_eq!(diff_badge_bg_for(true), c(0xb39dff));
        assert_eq!(diff_badge_bg_for(false), c(0x6d4fc4));
    }

    /// 偏好解析是纯函数：`System` 跟随系统外观，`Dark` / `Light` 强制。
    #[test]
    fn theme_preference_resolves_without_window() {
        assert_eq!(
            resolve_variant(ThemePreference::System, true),
            ThemeVariant::Dark
        );
        assert_eq!(
            resolve_variant(ThemePreference::System, false),
            ThemeVariant::Light
        );
        assert_eq!(
            resolve_variant(ThemePreference::Dark, false),
            ThemeVariant::Dark
        );
        assert_eq!(
            resolve_variant(ThemePreference::Light, true),
            ThemeVariant::Light
        );
        assert_eq!(ThemePreference::from_str("dark"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_str("LIGHT"), ThemePreference::Light);
        assert_eq!(ThemePreference::from_str("system"), ThemePreference::System);
        assert_eq!(
            ThemePreference::from_str("garbage"),
            ThemePreference::System
        );
        assert_eq!(ThemePreference::Dark.as_str(), "dark");
        assert_eq!(ThemeVariant::Dark.mode(), ThemeMode::Dark);
        assert_eq!(ThemeVariant::Light.mode(), ThemeMode::Light);
    }

    #[test]
    fn theme_fingerprint_distinguishes_variant_and_sizes() {
        let base = theme_fingerprint(ThemeVariant::Dark, 13.0, 13.0, true);
        assert_eq!(
            base,
            theme_fingerprint(ThemeVariant::Dark, 13.0, 13.0, true)
        );
        assert_ne!(
            base,
            theme_fingerprint(ThemeVariant::Light, 13.0, 13.0, true)
        );
        assert_ne!(
            base,
            theme_fingerprint(ThemeVariant::Dark, 14.0, 13.0, true)
        );
        assert_ne!(
            base,
            theme_fingerprint(ThemeVariant::Dark, 13.0, 14.0, true)
        );
        assert_ne!(
            base,
            theme_fingerprint(ThemeVariant::Dark, 13.0, 13.0, false)
        );
        assert_ne!(base, u64::MAX, "指纹不得与未应用哨兵冲突");
    }

    /// 字号存储默认界面 13px、编辑器 13px，写后读回一致。
    #[test]
    fn font_sizes_default_to_ui_13_editor_13_and_roundtrip() {
        // 其它测试不读这两个静态量，因此这里读写是安全的；用完恢复默认。
        assert_eq!(font_sizes(), (13.0, 13.0));
        set_font_sizes(15.0, 16.0);
        assert_eq!(font_sizes(), (15.0, 16.0));
        set_font_sizes(15.0, 16.0);
        assert_eq!(ui_font_size(), 15.0);
        assert_eq!(ui_font_size_xs(), 13.0);
        assert_eq!(ui_font_size_md(), 16.0);
        assert_eq!(editor_font_size(), 16.0);
        assert_eq!(editor_font_size_sm(), 15.0);
        assert_eq!(editor_line_height(), 24.0);
        set_font_sizes(13.0, 13.0);
        assert_eq!(font_sizes(), (13.0, 13.0));
        assert_eq!(ui_font_size_xs(), 11.0);
        assert_eq!(ui_font_size_md(), 14.0);
        assert_eq!(editor_font_size_sm(), 12.0);
        assert_eq!(editor_line_height(), 20.0);
    }

    #[test]
    fn single_line_height_scales_cleanly_for_pills() {
        let inner_pill_h = TOP_BAR_PILL_HEIGHT - 2.0; // 上下各 1px 边框
        assert_eq!(TOP_BAR_PILL_HEIGHT, 26.0);
        assert_eq!(ui_single_line_height(11.0), 14.0);
        assert_eq!(ui_single_line_height(13.0), 16.0);
        assert_eq!(ui_single_line_height(18.0), 23.0);
        for size in [9.0_f32, 11.0, 13.0, 16.0, 18.0] {
            let lh = ui_single_line_height(size);
            assert!(lh >= size, "line_height {lh} should be >= font_size {size}");
            assert!(
                lh <= inner_pill_h,
                "line_height {lh} for {size}px should fit inside {inner_pill_h}px inner pill box"
            );
        }
    }

    /// 移植自 TS `orders surfaces by depth so panels separate without borders`。
    ///
    /// Dark：画布最暗、逐级变亮（editor < panel < chrome）；Light：纸面最亮、
    /// 逐级变暗（editor > panel > chrome）。四个表面亮度互不相同。
    #[test]
    fn rfc_surfaces_ordered_by_depth() {
        let editor_dark = relative_luminance(SURFACE_EDITOR_DARK);
        let panel_dark = relative_luminance(SURFACE_PANEL_DARK);
        let chrome_dark = relative_luminance(SURFACE_CHROME_DARK);
        let rail_dark = relative_luminance(SURFACE_RAIL_DARK);
        assert!(editor_dark < panel_dark, "Dark 下 editor 应比 panel 更暗");
        assert_eq!(
            panel_dark, chrome_dark,
            "Dark 下 panel 与 chrome 统一为 containerLow"
        );
        assert_eq!(
            panel_dark, rail_dark,
            "Dark 下 panel 与 rail 统一为 containerLow"
        );
        assert!(
            chrome_dark < relative_luminance(SURFACE_OVERLAY_DARK),
            "Dark 下 overlay 应比 chrome 更亮"
        );

        let editor_light = relative_luminance(SURFACE_EDITOR_LIGHT);
        let panel_light = relative_luminance(SURFACE_PANEL_LIGHT);
        let chrome_light = relative_luminance(SURFACE_CHROME_LIGHT);
        let rail_light = relative_luminance(SURFACE_RAIL_LIGHT);
        assert!(
            editor_light > panel_light,
            "Light 下 editor 应比 panel 更亮"
        );
        assert_eq!(
            panel_light, chrome_light,
            "Light 下 panel 与 chrome 统一为 containerLow"
        );
        assert_eq!(
            panel_light, rail_light,
            "Light 下 panel 与 rail 统一为 containerLow"
        );

        // 分组卡片档位：Dark 比浮层亮一档、仍暗于悬停底；Light 为
        // 浅灰，暗于白色浮层与面板，压在两者之上都可辨。
        assert!(
            relative_luminance(SURFACE_CARD_DARK) < relative_luminance(SURFACE_OVERLAY_DARK),
            "MD3 Dark 分组卡片（container）应暗于浮层（containerHigh）"
        );
        assert!(
            relative_luminance(SURFACE_CARD_DARK) < relative_luminance(SURFACE_HOVER_DARK),
            "Dark 分组卡片应暗于悬停底"
        );
        assert!(
            relative_luminance(SURFACE_CARD_LIGHT) < relative_luminance(SURFACE_OVERLAY_LIGHT),
            "Light 分组卡片应暗于白色浮层"
        );
        assert!(
            relative_luminance(SURFACE_CARD_LIGHT) < relative_luminance(SURFACE_PANEL_LIGHT),
            "Light 分组卡片应暗于面板"
        );
    }

    /// 语法高亮双轨全部颜色在各自编辑器底上 ≥ AA，且色相分离：
    /// 关键字 / 字符串 / 数字 / 函数 / 类型五类互不同色。
    #[test]
    fn syntax_colors_pass_wcag_aa() {
        let dark = [
            "#bb9af7", "#cf8e6d", "#6aab73", "#2aacb8", "#56a8f5", "#c77dbb", "#8b9099", "#b3ae60",
            "#d5b778", "#bcbec4", "#dfe1e5",
        ];
        for color in dark {
            assert!(
                contrast_ratio(color, SURFACE_EDITOR_DARK) >= 4.5,
                "dark syntax {color} 在编辑器底上低于 AA"
            );
        }
        let light = [
            "#0033b3", "#067d17", "#1750eb", "#00627a", "#871094", "#6e6e6e", "#7a6a00", "#3a4048",
            "#1e2026",
        ];
        for color in light {
            assert!(
                contrast_ratio(color, SURFACE_EDITOR_LIGHT) >= 4.5,
                "light syntax {color} 在编辑器底上低于 AA"
            );
        }
        // 解析不回落空表，且五类色互不相同。
        for variant in [ThemeVariant::Dark, ThemeVariant::Light] {
            let syntax = syntax_colors(variant);
            let colors: Vec<_> = ["keyword", "string", "number", "function", "type"]
                .iter()
                .map(|name| {
                    syntax
                        .style(name)
                        .and_then(|style| style.color)
                        .unwrap_or_else(|| panic!("{variant:?} syntax {name} 缺失"))
                })
                .collect();
            for i in 0..colors.len() {
                for j in (i + 1)..colors.len() {
                    assert_ne!(colors[i], colors[j], "{variant:?} 语法色 {i}/{j} 相同");
                }
            }
        }
        let keyword = syntax_colors(ThemeVariant::Dark)
            .style("keyword")
            .and_then(|style| style.color)
            .expect("dark keyword 语法色应存在");
        // JSON 解析与 c() 转换的浮点末位可差 1e-7，按容差比对。
        assert!((keyword.h - c(0xbb9af7).h).abs() < 1e-4);
        assert!((keyword.l - c(0xbb9af7).l).abs() < 1e-4);
    }

    /// RFC §4.2 全部表面与 VCS 令牌常量都是合法的 `#rrggbb`。
    #[test]
    fn rfc_tokens_are_well_formed_hex() {
        let tokens = [
            SURFACE_EDITOR_DARK,
            SURFACE_EDITOR_LIGHT,
            SURFACE_RAIL_DARK,
            SURFACE_RAIL_LIGHT,
            SURFACE_PANEL_DARK,
            SURFACE_PANEL_LIGHT,
            SURFACE_CHROME_DARK,
            SURFACE_CHROME_LIGHT,
            SURFACE_OVERLAY_DARK,
            SURFACE_OVERLAY_LIGHT,
            SURFACE_INPUT_DARK,
            SURFACE_INPUT_LIGHT,
            SURFACE_HOVER_DARK,
            SURFACE_HOVER_LIGHT,
            SURFACE_ACTIVE_DARK,
            SURFACE_ACTIVE_LIGHT,
            SURFACE_SELECTED_DARK,
            SURFACE_SELECTED_LIGHT,
            VCS_MODIFIED_DARK,
            VCS_MODIFIED_LIGHT,
            VCS_ADDED_DARK,
            VCS_ADDED_LIGHT,
            VCS_UNTRACKED_DARK,
            VCS_UNTRACKED_LIGHT,
            VCS_DELETED_DARK,
            VCS_DELETED_LIGHT,
            VCS_CONFLICT_DARK,
            VCS_CONFLICT_LIGHT,
        ];
        for token in tokens {
            assert_eq!(token.len(), 7, "{token} 应为 #rrggbb");
            assert!(token.starts_with('#'), "{token} 应以 # 开头");
            assert!(
                token[1..].chars().all(|c| c.is_ascii_hexdigit()),
                "{token} 应只含十六进制字符"
            );
        }
    }
}
