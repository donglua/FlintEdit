//! 胶囊标签原语（Phase 1）。
//!
//! 小圆角徽标：状态计数（`3`）、分支名、VCS 状态词等。底色与文字色
//! 按语义取自 [`FlintEditColors`] 的 VCS 色与 Diff 底色，
//! 不在调用点手写十六进制。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 胶囊语义（调用方按语义选，不按颜色选）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PillTone {
    /// 中性（计数、分支名）。
    #[default]
    Neutral,
    /// 强调（当前选中项）。
    Accent,
    /// 已修改。
    Modified,
    /// 新增。
    Added,
    /// 未追踪。
    Untracked,
    /// 已删除。
    Deleted,
    /// 冲突。
    Conflict,
}

/// 语义 →（底色，文字色）的纯函数（可单测）。
pub fn pill_style(tone: PillTone, palette: &FlintEditColors) -> (Hsla, Hsla) {
    match tone {
        PillTone::Neutral => (palette.surface_hover, palette.text_muted),
        PillTone::Accent => (palette.accent, palette.accent_fg),
        PillTone::Modified => (palette.diff_hunk_bg, palette.vcs_modified),
        PillTone::Added => (palette.diff_add_bg, palette.vcs_added),
        PillTone::Untracked => (palette.diff_hunk_bg, palette.vcs_untracked),
        PillTone::Deleted => (palette.diff_del_bg, palette.vcs_deleted),
        PillTone::Conflict => (palette.merge_conflict_bg, palette.vcs_conflict),
    }
}

/// 渲染胶囊：`pill("3", PillTone::Modified, &palette)`。
pub fn pill(text: impl Into<SharedString>, tone: PillTone, palette: &FlintEditColors) -> Div {
    let (bg, fg) = pill_style(tone, palette);
    div()
        .flex()
        .flex_shrink_0()
        .whitespace_nowrap()
        .items_center()
        .justify_center()
        .px_2()
        .py_0()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
        .text_color(fg)
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_style_uses_vcs_semantic_colors() {
        let palette = FlintEditColors::darcula();
        assert_eq!(
            pill_style(PillTone::Modified, &palette),
            (palette.diff_hunk_bg, palette.vcs_modified)
        );
        assert_eq!(
            pill_style(PillTone::Added, &palette),
            (palette.diff_add_bg, palette.vcs_added)
        );
        assert_eq!(
            pill_style(PillTone::Conflict, &palette),
            (palette.merge_conflict_bg, palette.vcs_conflict)
        );
        assert_eq!(
            pill_style(PillTone::Neutral, &palette),
            (palette.surface_hover, palette.text_muted)
        );
        // 底色与文字色不得重合（否则胶囊是隐形的）。
        for tone in [
            PillTone::Neutral,
            PillTone::Accent,
            PillTone::Modified,
            PillTone::Added,
            PillTone::Untracked,
            PillTone::Deleted,
            PillTone::Conflict,
        ] {
            let (bg, fg) = pill_style(tone, &palette);
            assert_ne!(bg, fg, "{tone:?} 的底色与文字色不应相同");
        }
    }

    #[test]
    fn pill_renders_without_app() {
        let palette = FlintEditColors::darcula();
        for tone in [
            PillTone::Neutral,
            PillTone::Accent,
            PillTone::Modified,
            PillTone::Added,
            PillTone::Untracked,
            PillTone::Deleted,
            PillTone::Conflict,
        ] {
            let _ = pill("3", tone, &palette);
        }
    }
}
