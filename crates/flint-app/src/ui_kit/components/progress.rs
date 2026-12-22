//! 进度指示原语（MD3 Linear progress，docs/DESIGN.md §8）。
//!
//! 4px 高、全圆端点，轨道 surfaceVariant 档
//! （`surface_active`）、指示 `accent`。有总量用确定进度
//! [`linear_progress`]，无总量的后台任务用不确定进度
//! [`indeterminate_progress`]（指示段往复滑动，仅挂载期间
//! 调度帧，任务结束即卸载，不影响空闲功耗）。
//! Diff 红绿比例条是分段变体 [`segmented_progress`]。

use std::time::Duration;

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 线性进度高（§8）。
pub const PROGRESS_HEIGHT: f32 = 4.;
/// 不确定进度一个往复周期。
pub const INDETERMINATE_PERIOD: Duration = Duration::from_millis(1200);

/// 进度比例钳制到 0..=1（NaN 归零，不画出轨道外）。
pub fn clamp_fraction(fraction: f32) -> f32 {
    if fraction.is_nan() {
        0.
    } else {
        fraction.clamp(0., 1.)
    }
}

/// 确定进度：`linear_progress(0.4, &palette)`，宽度由调用方
/// 链式 `.w(...)` / `.flex_1()` 决定（默认占满父宽）。
pub fn linear_progress(fraction: f32, palette: &FlintEditColors) -> Div {
    div()
        .w_full()
        .h(px(PROGRESS_HEIGHT))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(palette.surface_active)
        .child(
            div()
                .w(relative(clamp_fraction(fraction)))
                .h_full()
                .rounded_full()
                .bg(palette.accent),
        )
}

/// 不确定进度：指示段占轨道 1/3，往复滑动。`id` 在同一
/// 父级内唯一；只在任务进行中挂载。
pub fn indeterminate_progress(id: impl Into<ElementId>, palette: &FlintEditColors) -> Div {
    let accent = palette.accent;
    div()
        .relative()
        .w_full()
        .h(px(PROGRESS_HEIGHT))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(palette.surface_active)
        .child(
            div()
                .absolute()
                .top_0()
                .left(relative(0.))
                .w(relative(1. / 3.))
                .h_full()
                .rounded_full()
                .bg(accent)
                .with_animation(
                    id,
                    Animation::new(INDETERMINATE_PERIOD)
                        .repeat()
                        .with_easing(crate::ui_kit::motion::ease_in_out_cubic),
                    // 三角波往复：t 0→1 映射位置 0→2/3→0，
                    // 指示段始终完整落在轨道内。
                    |el, t| {
                        let phase = if t < 0.5 { t * 2. } else { (1. - t) * 2. };
                        el.left(relative(phase * (2. / 3.)))
                    },
                ),
        )
}

/// 分段进度（Diff 比例条等）：`segments` 为（占比，颜色），
/// 占比按总和归一；全为 0 时只画中性轨道占位，不跳高。
pub fn segmented_progress(segments: &[(f32, Hsla)], height: f32, palette: &FlintEditColors) -> Div {
    let total: f32 = segments.iter().map(|(f, _)| clamp_fraction(*f)).sum();
    let mut bar = div()
        .flex()
        .flex_row()
        .w_full()
        .h(px(height))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(palette.surface_hover);
    if total > 0. {
        for (fraction, color) in segments {
            let share = clamp_fraction(*fraction) / total;
            if share > 0. {
                bar = bar.child(div().w(relative(share)).h_full().bg(*color));
            }
        }
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_fraction_bounds() {
        assert_eq!(clamp_fraction(-0.5), 0.);
        assert_eq!(clamp_fraction(0.4), 0.4);
        assert_eq!(clamp_fraction(1.5), 1.);
        assert_eq!(clamp_fraction(f32::NAN), 0.);
    }

    #[test]
    fn progress_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = linear_progress(0.4, &palette);
        let _ = linear_progress(2., &palette);
        let _ = indeterminate_progress("p-ind", &palette);
        let _ = segmented_progress(
            &[(30., palette.status_added), (10., palette.status_deleted)],
            6.,
            &palette,
        );
        let _ = segmented_progress(&[(0., palette.status_added)], 6., &palette);
    }
}
