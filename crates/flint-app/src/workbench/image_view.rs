//! 图片 Tab 视图：缩放状态、信息标签与棋盘格透明底。
//!
//! 像素解码走 GPUI 图片元素（`img`）：其资产加载器已支持
//! PNG/JPEG/GIF/WebP 栅格图与 SVG 矢量渲染，解码库本就在
//! 依赖树中，本模块不新增依赖。格式与尺寸由
//! `flint_core::image::probe_image` 读文件头得到。

use std::path::PathBuf;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use flint_core::image::ImageInfo;

/// 图片缩放模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZoomMode {
    /// 适配窗口：整图可见，不超过容器。
    #[default]
    Fit,
    /// 实际大小：1 像素对 1 逻辑像素，超出容器可滚动。
    Actual,
    /// 固定百分比（相对固有尺寸）。
    Percent(u32),
}

impl ZoomMode {
    /// 放大一档。Fit/Actual 先落到 100% 再步进，
    /// 保证百分比标签与实际显示一致。
    pub fn zoom_in(self) -> ZoomMode {
        let current = match self {
            ZoomMode::Fit | ZoomMode::Actual => 100,
            ZoomMode::Percent(p) => p,
        };
        ZoomMode::Percent((current + 25).min(800))
    }

    pub fn zoom_out(self) -> ZoomMode {
        let current = match self {
            ZoomMode::Fit | ZoomMode::Actual => 100,
            ZoomMode::Percent(p) => p,
        };
        ZoomMode::Percent(current.saturating_sub(25).max(10))
    }

    pub fn label(self) -> String {
        match self {
            ZoomMode::Fit => tr("Fit", "适配").to_string(),
            ZoomMode::Actual => "100%".to_string(),
            ZoomMode::Percent(p) => format!("{p}%"),
        }
    }
}

/// 一个图片 Tab 的视图状态（按路径存在 TabHost 里）。
pub struct ImageTabState {
    /// 图片的绝对路径（图片元素按路径加载）。
    pub abs_path: PathBuf,
    /// 文件头探测结果；探测失败为 `None`（尺寸未知）。
    pub info: Option<ImageInfo>,
    /// 文件字节数。
    pub byte_len: u64,
    pub zoom: ZoomMode,
    /// 实际大小/百分比模式下的滚动句柄。
    pub scroll: ScrollHandle,
}

impl ImageTabState {
    /// 读文件元信息并探测文件头。只读前 1 MiB：
    /// JPEG 帧头可能排在若干 APP 段之后，1 MiB 足够覆盖
    /// 常见文件；探测不到尺寸时按未知展示，不阻断打开。
    pub fn load(abs_path: PathBuf) -> Option<Self> {
        use std::io::Read;
        let byte_len = std::fs::metadata(&abs_path).ok()?.len();
        let mut head = Vec::new();
        if let Ok(file) = std::fs::File::open(&abs_path) {
            let _ = file.take(1024 * 1024).read_to_end(&mut head);
        }
        Some(Self {
            info: flint_core::image::probe_image(&head),
            abs_path,
            byte_len,
            zoom: ZoomMode::Fit,
            scroll: ScrollHandle::new(),
        })
    }

    /// 工具栏信息标签：`PNG · 640 × 480 · 12.3 KiB`。
    /// 尺寸或格式未知时省略对应段，不编造数字。
    pub fn info_label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(info) = self.info {
            parts.push(info.format.label().to_string());
            if let (Some(w), Some(h)) = (info.width, info.height) {
                parts.push(format!("{w} × {h}"));
            }
        }
        parts.push(format_byte_size(self.byte_len));
        parts.join(" · ")
    }

    fn intrinsic_size(&self) -> Option<(f32, f32)> {
        let info = self.info?;
        Some((info.width? as f32, info.height? as f32))
    }
}

/// 字节数的人类可读格式（1024 进制，一位小数）。
pub fn format_byte_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// 棋盘格透明底：绝对定位铺满父容器，图片元素叠在其上。
/// 两色取主题表面色，亮暗主题下都与编辑器背景可区分。
pub fn checkerboard(colors: &FlintEditColors) -> AnyElement {
    let light = colors.surface_hover;
    let dark = colors.sidebar_bg;
    canvas(
        |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window, _cx| {
            const CELL: f32 = 12.0;
            let origin = bounds.origin;
            let cols = (f32::from(bounds.size.width) / CELL).ceil() as i32;
            let rows = (f32::from(bounds.size.height) / CELL).ceil() as i32;
            for row in 0..rows {
                for col in 0..cols {
                    let color = if (row + col) % 2 == 0 { light } else { dark };
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(
                                origin.x + px(col as f32 * CELL),
                                origin.y + px(row as f32 * CELL),
                            ),
                            size: size(px(CELL), px(CELL)),
                        },
                        color,
                    ));
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// 按缩放模式构造图片元素。解码失败时画失败占位，
/// 而不是留空白让用户以为文件是空的。
pub fn image_element(state: &ImageTabState, colors: &FlintEditColors) -> AnyElement {
    let muted = colors.text_muted;
    let mut el = img(state.abs_path.clone()).with_fallback(move || {
        div()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(muted)
            .child(tr("Could not decode this image", "无法解码该图片"))
            .into_any_element()
    });
    el = match state.zoom {
        ZoomMode::Fit => el.max_w_full().max_h_full(),
        ZoomMode::Actual => match state.intrinsic_size() {
            Some((w, h)) => el.w(px(w)).h(px(h)).flex_shrink_0(),
            None => el.flex_shrink_0(),
        },
        ZoomMode::Percent(p) => match state.intrinsic_size() {
            Some((w, h)) => {
                let scale = p as f32 / 100.0;
                el.w(px(w * scale)).h(px(h * scale)).flex_shrink_0()
            }
            None => el.flex_shrink_0(),
        },
    };
    el.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_and_clamps() {
        assert_eq!(ZoomMode::Fit.zoom_in(), ZoomMode::Percent(125));
        assert_eq!(ZoomMode::Actual.zoom_out(), ZoomMode::Percent(75));
        assert_eq!(ZoomMode::Percent(800).zoom_in(), ZoomMode::Percent(800));
        assert_eq!(ZoomMode::Percent(10).zoom_out(), ZoomMode::Percent(10));
        assert_eq!(ZoomMode::Fit.label(), "Fit");
        assert_eq!(ZoomMode::Percent(150).label(), "150%");
    }

    #[test]
    fn byte_size_formatting() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(1024), "1.0 KiB");
        assert_eq!(format_byte_size(1536), "1.5 KiB");
        assert_eq!(format_byte_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
