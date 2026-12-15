//! 图片文件识别与文件头探测。
//!
//! 只解析文件头拿格式与像素尺寸，不做像素解码：解码由 UI 层的
//! 图片元素负责（其依赖树已包含解码库），内核保持零新增依赖。
//! 探测失败返回 `None`，调用方按「尺寸未知」展示而不是报错——
//! 文件头损坏时解码层会给出自己的失败占位。

/// 支持以图片方式打开的扩展名（小写，不含点）。
pub const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];

/// 路径是否为图片文件（按扩展名判定，大小写不敏感）。
pub fn is_image_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty() && IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
        }
        None => false,
    }
}

/// 图片格式（按文件头魔数判定，不信任扩展名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    WebP,
    Svg,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Gif => "GIF",
            ImageFormat::WebP => "WebP",
            ImageFormat::Svg => "SVG",
        }
    }
}

/// 文件头探测结果。`width`/`height` 为像素尺寸；
/// SVG 无固有像素尺寸时取 `width`/`height` 属性或 viewBox，
/// 都缺失时为 `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// 探测图片文件头。入参可以是文件前若干字节（JPEG 的帧头可能
/// 出现在较后位置，调用方应给足字节；给全文件也可）。
pub fn probe_image(bytes: &[u8]) -> Option<ImageInfo> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        // IHDR 固定在偏移 8：长度(4) + "IHDR"(4) + 宽(4 BE) + 高(4 BE)。
        let (width, height) = if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
            (
                Some(u32::from_be_bytes(bytes[16..20].try_into().ok()?)),
                Some(u32::from_be_bytes(bytes[20..24].try_into().ok()?)),
            )
        } else {
            (None, None)
        };
        return Some(ImageInfo {
            format: ImageFormat::Png,
            width,
            height,
        });
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (width, height) = if bytes.len() >= 10 {
            (
                Some(u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32),
                Some(u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32),
            )
        } else {
            (None, None)
        };
        return Some(ImageInfo {
            format: ImageFormat::Gif,
            width,
            height,
        });
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let (width, height) = jpeg_dimensions(bytes);
        return Some(ImageInfo {
            format: ImageFormat::Jpeg,
            width,
            height,
        });
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (width, height) = webp_dimensions(bytes);
        return Some(ImageInfo {
            format: ImageFormat::WebP,
            width,
            height,
        });
    }
    if let Some(info) = probe_svg(bytes) {
        return Some(info);
    }
    None
}

/// 扫描 JPEG 段找帧头（SOF0/1/2 等）：段结构为 0xFF + 标记 +
/// 长度(2 BE，含自身) + 数据；帧头数据为精度(1) + 高(2) + 宽(2)。
fn jpeg_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            return (None, None);
        }
        let marker = bytes[i + 1];
        // 独立标记（无长度段）：TEM、RSTn、SOI、EOI。
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            i += 2;
            continue;
        }
        let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if seg_len < 2 {
            return (None, None);
        }
        // SOF 标记段：C0..CF 除 C4（DHT）、C8（JPG）、CC（DAC）。
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            if i + 9 <= bytes.len() {
                let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return (Some(width), Some(height));
            }
            return (None, None);
        }
        // SOS 之后是熵编码数据，帧头必在此前出现。
        if marker == 0xDA {
            return (None, None);
        }
        i += 2 + seg_len;
    }
    (None, None)
}

/// WebP 三种编码的尺寸位置各不相同：
/// - VP8X（扩展）：画布宽高各 24 位小端，存的是「尺寸减一」；
/// - VP8L（无损）：14 位宽高打包在签名字节之后；
/// - VP8 （有损）：帧头 3 字节后是 14 位宽高（低 14 位）。
fn webp_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() < 21 {
        return (None, None);
    }
    match &bytes[12..16] {
        b"VP8X" if bytes.len() >= 30 => {
            let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
            let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
            (Some(w), Some(h))
        }
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes(bytes[21..25].try_into().unwrap_or([0; 4]));
            (Some((bits & 0x3FFF) + 1), Some(((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8 " if bytes.len() >= 30 => {
            let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3FFF;
            let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3FFF;
            (Some(w), Some(h))
        }
        _ => (None, None),
    }
}

/// SVG 是文本：跳过 BOM、XML 声明、注释与 DOCTYPE 后，
/// 根元素必须是 `<svg`；尺寸取 width/height 属性（纯数字或 px），
/// 缺失时退到 viewBox 的宽高。
fn probe_svg(bytes: &[u8]) -> Option<ImageInfo> {
    let text = std::str::from_utf8(bytes.get(..bytes.len().min(64 * 1024))?).ok()?;
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("<?") {
            rest = &r[r.find("?>")? + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            rest = &r[r.find("-->")? + 3..];
        } else if rest
            .as_bytes()
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<!doctype"))
        {
            rest = &rest[rest.find('>')? + 1..];
        } else {
            break;
        }
    }
    let tag = rest.strip_prefix("<svg")?;
    // `<svg` 后必须是空白、`>` 或 `/`，避免 `<svgfoo` 误判。
    if !tag.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') {
        return None;
    }
    let tag_end = tag.find('>').unwrap_or(tag.len());
    let attrs = &tag[..tag_end];
    let width = svg_attr_number(attrs, "width");
    let height = svg_attr_number(attrs, "height");
    let (width, height) = match (width, height) {
        (Some(w), Some(h)) => (Some(w), Some(h)),
        _ => match svg_view_box(attrs) {
            Some((w, h)) => (width.or(Some(w)), height.or(Some(h))),
            None => (width, height),
        },
    };
    Some(ImageInfo {
        format: ImageFormat::Svg,
        width,
        height,
    })
}

/// 取 SVG 属性的数值部分（`width="120"`、`width='120px'`）。
/// 百分比等相对单位返回 `None`（无固有像素尺寸）。
fn svg_attr_number(attrs: &str, name: &str) -> Option<u32> {
    let value = svg_attr_value(attrs, name)?;
    let value = value.trim().strip_suffix("px").unwrap_or(value.trim());
    let number: f64 = value.parse().ok()?;
    (number > 0.0).then_some(number.round() as u32)
}

fn svg_view_box(attrs: &str) -> Option<(u32, u32)> {
    let value = svg_attr_value(attrs, "viewBox")?;
    let parts: Vec<f64> = value
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if parts.len() == 4 && parts[2] > 0.0 && parts[3] > 0.0 {
        Some((parts[2].round() as u32, parts[3].round() as u32))
    } else {
        None
    }
}

fn svg_attr_value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    // 属性名必须出现在词边界，避免 `stroke-width` 命中 `width`。
    let mut search = attrs;
    loop {
        let idx = search.find(name)?;
        let before_ok = idx == 0
            || search[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        let after = &search[idx + name.len()..];
        let after = after.trim_start();
        if before_ok {
            if let Some(after) = after.strip_prefix('=') {
                let after = after.trim_start();
                let quote = after.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &after[1..];
                    return inner.get(..inner.find(quote)?);
                }
                return None;
            }
        }
        search = &search[idx + name.len()..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_path_by_extension() {
        assert!(is_image_path("assets/logo.png"));
        assert!(is_image_path("PHOTO.JPG"));
        assert!(is_image_path("a/b/icon.SVG"));
        assert!(is_image_path("anim.gif"));
        assert!(is_image_path("x.webp"));
        assert!(!is_image_path("src/main.rs"));
        assert!(!is_image_path("archive.png.bak"));
        assert!(!is_image_path(".png"));
        assert!(!is_image_path("noext"));
    }

    #[test]
    fn probe_png_dimensions() {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&640u32.to_be_bytes());
        bytes.extend_from_slice(&480u32.to_be_bytes());
        let info = probe_image(&bytes).expect("png");
        assert_eq!(info.format, ImageFormat::Png);
        assert_eq!((info.width, info.height), (Some(640), Some(480)));
    }

    #[test]
    fn probe_gif_dimensions() {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&320u16.to_le_bytes());
        bytes.extend_from_slice(&200u16.to_le_bytes());
        let info = probe_image(&bytes).expect("gif");
        assert_eq!((info.width, info.height), (Some(320), Some(200)));
    }

    #[test]
    fn probe_jpeg_dimensions_after_app_segment() {
        // SOI + APP0（长度 16）+ SOF0（精度 8，高 1080，宽 1920）。
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        bytes.extend_from_slice(&[0u8; 14]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&1080u16.to_be_bytes());
        bytes.extend_from_slice(&1920u16.to_be_bytes());
        let info = probe_image(&bytes).expect("jpeg");
        assert_eq!((info.width, info.height), (Some(1920), Some(1080)));
    }

    #[test]
    fn probe_webp_vp8x_dimensions() {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&22u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBPVP8X");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 4]); // flags + reserved
        bytes.extend_from_slice(&[0x7F, 0x02, 0x00]); // 宽-1 = 639
        bytes.extend_from_slice(&[0xDF, 0x01, 0x00]); // 高-1 = 479
        let info = probe_image(&bytes).expect("webp");
        assert_eq!((info.width, info.height), (Some(640), Some(480)));
    }

    #[test]
    fn probe_svg_attributes_and_view_box() {
        let info = probe_image(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80px"></svg>"#,
        )
        .expect("svg attrs");
        assert_eq!((info.width, info.height), (Some(120), Some(80)));

        let info = probe_image(
            br#"<?xml version="1.0"?><!-- c --><svg viewBox="0 0 24 24" stroke-width="2"></svg>"#,
        )
        .expect("svg viewBox");
        assert_eq!((info.width, info.height), (Some(24), Some(24)));

        let info = probe_image(br#"<svg width="100%" height="100%"></svg>"#).expect("svg pct");
        assert_eq!((info.width, info.height), (None, None));
    }

    #[test]
    fn probe_rejects_non_images() {
        assert!(probe_image(b"hello world").is_none());
        assert!(probe_image(b"<html><body>x</body></html>").is_none());
        assert!(probe_image(b"<svgfoo></svgfoo>").is_none());
        assert!(probe_image(&[]).is_none());
        // Byte index 9 falls inside a 3-byte UTF-8 char ("中文中文" = 12 bytes).
        assert!(probe_image("中文中文中文".as_bytes()).is_none());
    }
}
