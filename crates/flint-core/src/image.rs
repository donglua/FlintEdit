//! 图片文件识别与文件头探测。
//!
//! 只解析文件头拿格式与像素尺寸，不做像素解码：解码由 UI 层的
//! 图片元素负责（其依赖树已包含解码库），内核保持零新增依赖。
//! 探测失败返回 `None`，调用方按「尺寸未知」展示而不是报错——
//! 文件头损坏时解码层会给出自己的失败占位。

/// 支持以图片方式打开的扩展名（小写，不含点）。
pub const IMAGE_EXTENSIONS: [&str; 8] =
    ["png", "jpg", "jpeg", "gif", "webp", "svg", "heic", "heif"];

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
    Heif,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Gif => "GIF",
            ImageFormat::WebP => "WebP",
            ImageFormat::Svg => "SVG",
            ImageFormat::Heif => "HEIF",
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
    if let Some(info) = probe_heif(bytes) {
        return Some(info);
    }
    if let Some(info) = probe_svg(bytes) {
        return Some(info);
    }
    None
}

/// ISOBMFF Box 视图。
struct IsoBox<'a> {
    kind: [u8; 4],
    body: &'a [u8],
    end: usize,
}

/// 安全解析单个 ISOBMFF Box（支持 `size == 0` 直至末尾与 `size == 1` 64 位扩展长度）。
/// 任何截断、长度非法或溢出都返回 `None`，绝不 panic。
fn read_iso_box(bytes: &[u8], start: usize) -> Option<IsoBox<'_>> {
    let size_slice = bytes.get(start..start.checked_add(4)?)?;
    let size32 = u32::from_be_bytes(size_slice.try_into().ok()?);
    let kind_start = start.checked_add(4)?;
    let kind_end = kind_start.checked_add(4)?;
    let kind: [u8; 4] = bytes.get(kind_start..kind_end)?.try_into().ok()?;

    let (header_len, box_size) = if size32 == 0 {
        (8usize, bytes.len().checked_sub(start)?)
    } else if size32 == 1 {
        let ext_start = start.checked_add(8)?;
        let ext_end = ext_start.checked_add(8)?;
        let size64 = u64::from_be_bytes(bytes.get(ext_start..ext_end)?.try_into().ok()?);
        let size = usize::try_from(size64).ok()?;
        if size < 16 {
            return None;
        }
        (16usize, size)
    } else {
        let size = size32 as usize;
        if size < 8 {
            return None;
        }
        (8usize, size)
    };

    let body_start = start.checked_add(header_len)?;
    let end = start.checked_add(box_size)?;
    if end > bytes.len() || body_start > end {
        return None;
    }
    Some(IsoBox {
        kind,
        body: &bytes[body_start..end],
        end,
    })
}

/// 识别 ISOBMFF 中的 HEIF/HEIC 文件并提取 `meta -> iprp -> ipco -> ispe` 像素尺寸。
///
/// 会显式排除 `avif` / `avis` 品牌（即使其 `compatible_brands` 含 `mif1`），
/// 避免把 AVIF 误判为 HEIF。
fn probe_heif(bytes: &[u8]) -> Option<ImageInfo> {
    const HEIF_BRANDS: [&[u8; 4]; 8] = [
        b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1", b"heis", b"heim",
    ];
    const AVIF_BRANDS: [&[u8; 4]; 2] = [b"avif", b"avis"];

    let ftyp = read_iso_box(bytes, 0)?;
    if &ftyp.kind != b"ftyp" || ftyp.body.len() < 8 {
        return None;
    }
    let major: &[u8; 4] = ftyp.body.get(0..4)?.try_into().ok()?;
    let compat = ftyp.body.get(8..).unwrap_or(&[]);

    let compat_brands = compat.as_chunks::<4>().0;
    let is_avif = AVIF_BRANDS.contains(&major)
        || compat_brands
            .iter()
            .any(|b| AVIF_BRANDS.iter().any(|a| a.as_slice() == b.as_slice()));
    if is_avif {
        return None;
    }

    let is_heif = HEIF_BRANDS.contains(&major)
        || compat_brands
            .iter()
            .any(|b| HEIF_BRANDS.iter().any(|h| h.as_slice() == b.as_slice()));
    if !is_heif {
        return None;
    }

    let (width, height) = heif_dimensions(bytes, ftyp.end);
    Some(ImageInfo {
        format: ImageFormat::Heif,
        width,
        height,
    })
}

/// 沿顶层 `meta`（FullBox）-> `iprp` -> `ipco` -> `ispe`（FullBox）读取尺寸。
/// 若存在多个 `ispe`（例如缩略图与主图并存），取面积最大的一项。
fn heif_dimensions(bytes: &[u8], mut offset: usize) -> (Option<u32>, Option<u32>) {
    while offset < bytes.len() {
        let Some(top) = read_iso_box(bytes, offset) else {
            break;
        };
        if &top.kind == b"meta" {
            // `meta` 是 FullBox：跳过 version(1) + flags(3)。
            if let Some(meta_children) = top.body.get(4..) {
                if let Some((w, h)) = find_ispe_in_meta(meta_children) {
                    return (Some(w), Some(h));
                }
            }
        }
        if top.end <= offset {
            break;
        }
        offset = top.end;
    }
    (None, None)
}

fn find_ispe_in_meta(meta_children: &[u8]) -> Option<(u32, u32)> {
    let mut offset = 0usize;
    while offset < meta_children.len() {
        let b = read_iso_box(meta_children, offset)?;
        if &b.kind == b"iprp" {
            if let Some(dims) = find_ispe_in_iprp(b.body) {
                return Some(dims);
            }
        }
        if b.end <= offset {
            break;
        }
        offset = b.end;
    }
    None
}

fn find_ispe_in_iprp(iprp_body: &[u8]) -> Option<(u32, u32)> {
    let mut offset = 0usize;
    while offset < iprp_body.len() {
        let b = read_iso_box(iprp_body, offset)?;
        if &b.kind == b"ipco" {
            if let Some(dims) = find_best_ispe_in_ipco(b.body) {
                return Some(dims);
            }
        }
        if b.end <= offset {
            break;
        }
        offset = b.end;
    }
    None
}

fn find_best_ispe_in_ipco(ipco_body: &[u8]) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    let mut best_area = 0u64;
    let mut offset = 0usize;
    while offset < ipco_body.len() {
        let b = read_iso_box(ipco_body, offset)?;
        if &b.kind == b"ispe" && b.body.len() >= 12 {
            // `ispe` 是 FullBox：version(1) + flags(3) + width(4 BE) + height(4 BE)。
            let w = u32::from_be_bytes(b.body.get(4..8)?.try_into().ok()?);
            let h = u32::from_be_bytes(b.body.get(8..12)?.try_into().ok()?);
            let area = (w as u64).checked_mul(h as u64)?;
            if w > 0 && h > 0 && area > best_area {
                best = Some((w, h));
                best_area = area;
            }
        }
        if b.end <= offset {
            break;
        }
        offset = b.end;
    }
    best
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
        assert!(is_image_path("photo.heic"));
        assert!(is_image_path("IMG_0001.HEIF"));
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

    fn iso_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn iso_full_box(kind: &[u8; 4], version: u8, flags: [u8; 3], payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(4 + payload.len());
        body.push(version);
        body.extend_from_slice(&flags);
        body.extend_from_slice(payload);
        iso_box(kind, &body)
    }

    fn synthetic_ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let mut body = Vec::with_capacity(8 + compat.len() * 4);
        body.extend_from_slice(major);
        body.extend_from_slice(&0u32.to_be_bytes()); // minor_version
        for brand in compat {
            body.extend_from_slice(*brand);
        }
        iso_box(b"ftyp", &body)
    }

    #[test]
    fn probe_heic_dimensions_from_ispe() {
        let mut ispe_thumb = Vec::new();
        ispe_thumb.extend_from_slice(&320u32.to_be_bytes());
        ispe_thumb.extend_from_slice(&240u32.to_be_bytes());
        let mut ispe_main = Vec::new();
        ispe_main.extend_from_slice(&4032u32.to_be_bytes());
        ispe_main.extend_from_slice(&3024u32.to_be_bytes());

        let mut ipco_body = Vec::new();
        ipco_body.extend_from_slice(&iso_full_box(b"ispe", 0, [0; 3], &ispe_thumb));
        ipco_body.extend_from_slice(&iso_full_box(b"ispe", 0, [0; 3], &ispe_main));
        let iprp = iso_box(b"iprp", &iso_box(b"ipco", &ipco_body));
        let meta = iso_full_box(b"meta", 0, [0; 3], &iprp);

        let mut bytes = synthetic_ftyp(b"heic", &[b"mif1", b"heic"]);
        bytes.extend_from_slice(&meta);

        let info = probe_image(&bytes).expect("heic");
        assert_eq!(info.format, ImageFormat::Heif);
        assert_eq!((info.width, info.height), (Some(4032), Some(3024)));
    }

    #[test]
    fn probe_heif_extended_size_box() {
        let mut ispe_payload = Vec::new();
        ispe_payload.extend_from_slice(&1920u32.to_be_bytes());
        ispe_payload.extend_from_slice(&1080u32.to_be_bytes());
        let iprp = iso_box(
            b"iprp",
            &iso_box(b"ipco", &iso_full_box(b"ispe", 0, [0; 3], &ispe_payload)),
        );
        let meta_body = [vec![0u8; 4], iprp].concat();
        let ext_len = (16 + meta_body.len()) as u64;

        let mut bytes = synthetic_ftyp(b"mif1", &[b"msf1"]);
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"meta");
        bytes.extend_from_slice(&ext_len.to_be_bytes());
        bytes.extend_from_slice(&meta_body);

        let info = probe_image(&bytes).expect("heif ext");
        assert_eq!(info.format, ImageFormat::Heif);
        assert_eq!((info.width, info.height), (Some(1920), Some(1080)));
    }

    #[test]
    fn probe_rejects_avif_even_with_mif1() {
        let avif = synthetic_ftyp(b"avif", &[b"mif1", b"miaf"]);
        assert!(probe_image(&avif).is_none());
        let avis = synthetic_ftyp(b"mif1", &[b"avis"]);
        assert!(probe_image(&avis).is_none());
    }

    #[test]
    fn probe_heif_missing_ispe_and_malformed_boxes() {
        // 仅 ftyp 无 meta/ispe：仍识别为 HEIF，但尺寸为 None。
        let only_ftyp = synthetic_ftyp(b"heix", &[]);
        let info = probe_image(&only_ftyp).expect("heif no ispe");
        assert_eq!(info.format, ImageFormat::Heif);
        assert_eq!((info.width, info.height), (None, None));

        // 截断与非法长度 box（size < 8、size=1 截断、超大长度）：绝不 panic。
        assert!(probe_image(&[0, 0, 0, 4, b'f', b't', b'y', b'p']).is_none());
        assert!(probe_image(&[0, 0, 0, 1, b'f', b't', b'y', b'p', 0, 0]).is_none());

        let mut bad_meta = synthetic_ftyp(b"heic", &[]);
        bad_meta.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, b'm', b'e', b't', b'a']);
        let info = probe_image(&bad_meta).expect("heif bad meta");
        assert_eq!(info.format, ImageFormat::Heif);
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
