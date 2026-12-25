//! 图片 Tab 视图：缩放状态、信息标签与棋盘格透明底。
//!
//! 像素解码走 GPUI 图片元素（`img`）：其资产加载器已支持
//! PNG/JPEG/GIF/WebP 栅格图与 SVG 矢量渲染，解码库本就在
//! 依赖树中，本模块不新增依赖。格式与尺寸由
//! `flint_core::image::probe_image` 读文件头得到。

use std::path::PathBuf;
use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use flint_core::image::{ImageFormat as CoreImageFormat, ImageInfo};

/// macOS HEIC/HEIF 解码最大边长（像素）。
///
/// 4096 px 最长边对应最坏约 `4096 * 4096 * 4 = 64 MiB` BGRA 缓冲；
/// 相比 48 MP 原图（约 `8064 * 6048 * 4 ≈ 186 MiB`），可把单张照片内存
/// 压在安全区间，同时保留 4K 级清晰度。代价是 100% 缩放查看超高像素
/// 原图时会被 GPUI 从 4096 px 纹理放大。
#[cfg(target_os = "macos")]
const MAX_HEIF_DECODE_DIM: i32 = 4096;

/// 读取 HEIC/HEIF 文件的体积上限（256 MiB），避免异常文件导致 OOM。
pub const MAX_HEIF_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// HEIC/HEIF 异步解码状态。PNG/JPEG/GIF/WebP/SVG 始终保持 `Idle`。
#[derive(Clone, Default)]
pub enum HeifDecodeState {
    #[default]
    Idle,
    /// 后台解码中（macOS）。
    Loading,
    /// 解码完成，持有 BGRA 格式的 `RenderImage`（macOS）。
    Ready(Arc<RenderImage>),
    /// 解码失败，回落到失败占位。
    Failed,
}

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
    /// HEIC/HEIF 解码状态（其他格式保持 `Idle`，不改变既有行为）。
    pub heif: HeifDecodeState,
    /// 异步解码代次：用于丢弃文件重载前的过期解码结果。
    pub decode_generation: u64,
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
            heif: HeifDecodeState::Idle,
            decode_generation: 0,
        })
    }

    /// 是否按 HEIC/HEIF 路径处理。优先以文件头魔数为准；
    /// 文件头缺失/探测失败时仅对 `.heic` / `.heif` 扩展名回落。
    pub fn is_heif(&self) -> bool {
        if let Some(info) = self.info {
            return info.format == CoreImageFormat::Heif;
        }
        self.abs_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "heic" | "heif"))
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

#[cfg(target_os = "macos")]
fn image_placeholder(colors: &FlintEditColors, message: &'static str) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_size(px(crate::ui_kit::theme::ui_font_size()))
        .text_color(colors.text_muted)
        .child(message)
        .into_any_element()
}

fn apply_zoom(mut el: Img, state: &ImageTabState) -> Img {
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
    el
}

/// 按缩放模式构造图片元素。解码失败时画统一回退状态，
/// 而不是留空白或纯文本占位让用户无从操作。
pub fn image_element(
    state: &ImageTabState,
    colors: &FlintEditColors,
    weak_host: Option<WeakEntity<super::tabs::TabHost>>,
) -> AnyElement {
    use super::preview_fallback::{
        classify_heif_failure, render_preview_fallback_in_closure, PreviewFailureReason,
    };

    if state.is_heif() {
        #[cfg(target_os = "macos")]
        {
            return match &state.heif {
                HeifDecodeState::Idle | HeifDecodeState::Loading => image_placeholder(
                    colors,
                    tr("Decoding HEIC/HEIF image…", "正在解码 HEIC/HEIF 图片…"),
                ),
                HeifDecodeState::Failed => {
                    let reason = classify_heif_failure(state.byte_len, MAX_HEIF_FILE_BYTES, true);
                    render_preview_fallback_in_closure(
                        "image-heif-fallback",
                        state.abs_path.clone(),
                        reason,
                        *colors,
                        weak_host,
                    )
                }
                HeifDecodeState::Ready(render_img) => {
                    let fallback_path = state.abs_path.clone();
                    let fallback_colors = *colors;
                    let fallback_weak = weak_host.clone();
                    let el =
                        img(ImageSource::Render(render_img.clone())).with_fallback(move || {
                            render_preview_fallback_in_closure(
                                "image-heif-render-fallback",
                                fallback_path.clone(),
                                PreviewFailureReason::DecodeFailed,
                                fallback_colors,
                                fallback_weak.clone(),
                            )
                        });
                    apply_zoom(el, state).into_any_element()
                }
            };
        }
        #[cfg(not(target_os = "macos"))]
        {
            let reason = classify_heif_failure(state.byte_len, MAX_HEIF_FILE_BYTES, false);
            return render_preview_fallback_in_closure(
                "image-heif-unsupported",
                state.abs_path.clone(),
                reason,
                *colors,
                weak_host,
            );
        }
    }

    let fallback_path = state.abs_path.clone();
    let fallback_colors = *colors;
    let fallback_weak = weak_host;
    let el = img(state.abs_path.clone()).with_fallback(move || {
        render_preview_fallback_in_closure(
            "image-decode-fallback",
            fallback_path.clone(),
            PreviewFailureReason::DecodeFailed,
            fallback_colors,
            fallback_weak.clone(),
        )
    });
    apply_zoom(el, state).into_any_element()
}

/// 在后台线程使用 macOS 原生 ImageIO 解码 HEIC/HEIF 为 BGRA `RenderImage`。
///
/// 采用最小 `extern "C"` FFI 直接链接 `ImageIO` / `CoreFoundation` / `CoreGraphics`，
/// 不引入 `objc2-image-io` 或任何 `Cargo.lock` 之外的新 crate。
/// 通过 `kCGImageSourceCreateThumbnailWithTransform` 自动应用 EXIF 方向，
/// 并通过 `kCGImageSourceThumbnailMaxPixelSize` 限制最长边 <= `MAX_HEIF_DECODE_DIM`。
/// 位图上下文直接使用 `premultipliedFirst | byteOrder32Little`（小端内存序为 BGRA），
/// 与 GPUI `RenderImage` 文档要求的 BGRA 布局一致，避免额外一次全图通道交换。
#[cfg(target_os = "macos")]
pub fn decode_heif_macos(abs_path: &std::path::Path) -> Option<Arc<RenderImage>> {
    let meta = std::fs::metadata(abs_path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_HEIF_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(abs_path).ok()?;
    let (width, height, bgra) = macos_imageio::decode_to_bgra(&bytes, MAX_HEIF_DECODE_DIM)?;
    let img_buf = image::RgbaImage::from_raw(width, height, bgra)?;
    let frame = image::Frame::new(img_buf);
    Some(Arc::new(RenderImage::new([frame])))
}

#[cfg(target_os = "macos")]
mod macos_imageio {
    use std::ffi::c_void;
    use std::ptr;

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFIndex = isize;
    type CFNumberType = CFIndex;

    type CGImageSourceRef = *const c_void;
    type CGImageRef = *const c_void;
    type CGColorSpaceRef = *const c_void;
    type CGContextRef = *const c_void;
    type CGFloat = f64;

    const K_CF_NUMBER_INT_TYPE: CFNumberType = 9;
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
    const K_CG_BITMAP_BYTE_ORDER_32_LITTLE: u32 = 2 << 12;

    #[repr(C)]
    struct OpaqueCallbacks([u8; 0]);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: CGFloat,
        y: CGFloat,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: CGFloat,
        height: CGFloat,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: OpaqueCallbacks;
        static kCFTypeDictionaryValueCallBacks: OpaqueCallbacks;

        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: CFNumberType,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        static kCGColorSpaceSRGB: CFStringRef;

        fn CGColorSpaceCreateWithName(name: CFStringRef) -> CGColorSpaceRef;
        fn CGColorSpaceRelease(space: CGColorSpaceRef);
        fn CGImageGetWidth(image: CGImageRef) -> usize;
        fn CGImageGetHeight(image: CGImageRef) -> usize;
        fn CGImageRelease(image: CGImageRef);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
        fn CGContextRelease(c: CGContextRef);
    }

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        static kCGImageSourceShouldCache: CFStringRef;
        static kCGImageSourceCreateThumbnailFromImageAlways: CFStringRef;
        static kCGImageSourceCreateThumbnailWithTransform: CFStringRef;
        static kCGImageSourceThumbnailMaxPixelSize: CFStringRef;

        fn CGImageSourceCreateWithData(
            data: CFDataRef,
            options: CFDictionaryRef,
        ) -> CGImageSourceRef;
        fn CGImageSourceCreateThumbnailAtIndex(
            isrc: CGImageSourceRef,
            index: usize,
            options: CFDictionaryRef,
        ) -> CGImageRef;
    }

    struct CfGuard(CFTypeRef);
    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    struct CgImageGuard(CGImageRef);
    impl Drop for CgImageGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGImageRelease(self.0) };
            }
        }
    }

    struct CgColorSpaceGuard(CGColorSpaceRef);
    impl Drop for CgColorSpaceGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGColorSpaceRelease(self.0) };
            }
        }
    }

    struct CgContextGuard(CGContextRef);
    impl Drop for CgContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGContextRelease(self.0) };
            }
        }
    }

    pub fn decode_to_bgra(bytes: &[u8], max_pixel_size: i32) -> Option<(u32, u32, Vec<u8>)> {
        if bytes.is_empty() || max_pixel_size <= 0 {
            return None;
        }
        let len = CFIndex::try_from(bytes.len()).ok()?;
        unsafe {
            let cf_data = CfGuard(CFDataCreate(ptr::null(), bytes.as_ptr(), len));
            if cf_data.0.is_null() {
                return None;
            }
            let source = CfGuard(CGImageSourceCreateWithData(cf_data.0, ptr::null()));
            if source.0.is_null() {
                return None;
            }

            let max_px = max_pixel_size;
            let cf_max_px = CfGuard(CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_INT_TYPE,
                (&max_px as *const i32).cast(),
            ));
            if cf_max_px.0.is_null() {
                return None;
            }

            let keys: [*const c_void; 4] = [
                kCGImageSourceShouldCache,
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
            ];
            let values: [*const c_void; 4] =
                [kCFBooleanTrue, kCFBooleanTrue, kCFBooleanTrue, cf_max_px.0];
            let options = CfGuard(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as CFIndex,
                ptr::addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
                ptr::addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
            ));
            if options.0.is_null() {
                return None;
            }

            let cg_image =
                CgImageGuard(CGImageSourceCreateThumbnailAtIndex(source.0, 0, options.0));
            if cg_image.0.is_null() {
                return None;
            }

            let width = CGImageGetWidth(cg_image.0);
            let height = CGImageGetHeight(cg_image.0);
            let max_dim = max_pixel_size as usize;
            if width == 0 || height == 0 || width > max_dim || height > max_dim {
                return None;
            }
            let w_u32 = u32::try_from(width).ok()?;
            let h_u32 = u32::try_from(height).ok()?;
            let bytes_per_row = width.checked_mul(4)?;
            let buf_len = bytes_per_row.checked_mul(height)?;
            let mut bgra = vec![0u8; buf_len];

            let color_space = CgColorSpaceGuard(CGColorSpaceCreateWithName(kCGColorSpaceSRGB));
            if color_space.0.is_null() {
                return None;
            }
            let bitmap_info =
                K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST | K_CG_BITMAP_BYTE_ORDER_32_LITTLE;
            let ctx = CgContextGuard(CGBitmapContextCreate(
                bgra.as_mut_ptr().cast(),
                width,
                height,
                8,
                bytes_per_row,
                color_space.0,
                bitmap_info,
            ));
            if ctx.0.is_null() {
                return None;
            }

            let rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: width as CGFloat,
                    height: height as CGFloat,
                },
            };
            CGContextDrawImage(ctx.0, rect, cg_image.0);
            Some((w_u32, h_u32, bgra))
        }
    }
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
