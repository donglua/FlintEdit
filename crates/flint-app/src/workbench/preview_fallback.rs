//! 统一「无法预览」回退空状态视图。
//!
//! 收敛所有现有预览失败/不可用路径：不支持的文件类型（如非 macOS 下的
//! HEIC/HEIF）、图片/HEIC 解码失败、二进制文件、文件过大（如超限 HEIC 或
//! 大文本建索引失败）、归档解析失败。
//!
//! 视觉遵循 MD3 明暗主题（无硬编码黑底），复用 `FlintButton` 的圆角填充/描边
//! 样式与 `render_stateful` 的焦点环/tab_index（宿主焦点链的 Tab 遍历
//! 未实测到达按钮，键盘触发不作保证）。
//! 外部动作通过 `platform::reveal_in_file_manager` 与
//! `platform::open_with_default_app` 参数数组执行，失败经 Toast 提示，绝不 panic。

use std::path::{Path, PathBuf};

use crate::i18n::{is_zh, tr};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

use super::tabs::{TabHost, TabHostEvent};

/// 单行文件名展示的最大 Unicode 字符数（防止极长文件名在窄窗撑爆布局）。
pub const MAX_FILENAME_CHARS: usize = 96;

/// 预览不可用原因分类（仅覆盖仓库内真实存在的错误类别）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFailureReason {
    /// 当前平台或预览器不支持该文件类型（如非 macOS 下的 HEIC/HEIF）。
    UnsupportedType,
    /// 图片 / HEIC 解码失败。
    DecodeFailed,
    /// 文件过大（超出解码体积上限或大文本索引失败）。
    FileTooLarge,
    /// 二进制文件（含 NUL 字节，不应按文本编辑）。
    Binary,
    /// 归档文件结构损坏或无法解析。
    ArchiveParseFailed,
    /// 超大文本建索引失败（文件确实大，但失败原因是索引而非体积本身）。
    IndexFailed,
}

impl PreviewFailureReason {
    /// 一行简要原因说明（按当前界面语言）。
    pub fn message(self) -> &'static str {
        match self {
            Self::UnsupportedType => tr(
                "This file type is not supported for preview.",
                "当前不支持预览此文件类型。",
            ),
            Self::DecodeFailed => tr("Could not decode this file.", "无法解码该文件。"),
            Self::FileTooLarge => tr("This file is too large to preview.", "文件过大，无法预览。"),
            Self::Binary => tr(
                "Binary file cannot be previewed as text.",
                "二进制文件无法按文本预览。",
            ),
            Self::ArchiveParseFailed => tr("Could not parse this archive.", "无法解析该归档文件。"),
            Self::IndexFailed => tr("Could not index this file.", "无法为该文件建索引。"),
        }
    }

    /// 图标选用（严格限定在 `FlintIcons` 已注册图标集合内）。
    pub fn icon_name(self) -> FlintIconName {
        match self {
            Self::ArchiveParseFailed => FlintIconName::Archive,
            Self::Binary => FlintIconName::FileCode,
            Self::UnsupportedType | Self::DecodeFailed | Self::FileTooLarge | Self::IndexFailed => {
                FlintIconName::File
            }
        }
    }
}

/// 根据 HEIC/HEIF 预览条件与文件体积判定失败类别。
pub fn classify_heif_failure(
    byte_len: u64,
    max_file_bytes: u64,
    supported_os: bool,
) -> PreviewFailureReason {
    if !supported_os {
        PreviewFailureReason::UnsupportedType
    } else if byte_len > max_file_bytes {
        PreviewFailureReason::FileTooLarge
    } else {
        PreviewFailureReason::DecodeFailed
    }
}

/// 统一标题文案。
pub fn fallback_title() -> &'static str {
    tr(
        "Preview is not available for this file type.",
        "无法预览此文件类型。",
    )
}

/// 主按钮文案（平台自适应）。
pub fn reveal_button_label() -> &'static str {
    if cfg!(target_os = "macos") {
        tr("Reveal in Finder", "在访达中显示")
    } else {
        tr("Show in File Manager", "在文件管理器中显示")
    }
}

/// 次按钮文案。
pub fn open_default_button_label() -> &'static str {
    tr("Open with Default App", "用默认应用打开")
}

/// 安全解析单个 ASCII 十六进制字符。
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 对文件名执行 UTF-8 百分号解码（例如 `%E7%BB%8F...` -> `经...`）。
///
/// 规则：
/// - 合法连续 `%XX` 字节序列按 UTF-8 解码；
/// - 非法/不完整的 `%` 转义原样保留，绝不 panic 或丢字符；
/// - 解码后的连续字节若不是合法 UTF-8，整段保留原始 `%XX` 文本，避免产生替换符乱码。
pub fn percent_decode_filename(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let run_start = i;
            let mut decoded: Vec<u8> = Vec::new();
            while i + 2 < bytes.len() && bytes[i] == b'%' {
                let Some(hi) = hex_nibble(bytes[i + 1]) else {
                    break;
                };
                let Some(lo) = hex_nibble(bytes[i + 2]) else {
                    break;
                };
                decoded.push((hi << 4) | lo);
                i += 3;
            }
            if decoded.is_empty() {
                // 不完整或非法 `%` 转义：原样保留 `%` 字符并前移 1 字节。
                out.push('%');
                i += 1;
            } else if let Ok(text) = std::str::from_utf8(&decoded) {
                out.push_str(text);
            } else {
                // 无效 UTF-8 字节序列：安全保留原始百分号编码片段。
                out.push_str(&raw[run_start..i]);
            }
        } else {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// 从路径提取真实文件名并做 UTF-8 百分号解码。
pub fn display_filename(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    percent_decode_filename(&raw)
}

/// 单行截断（按 Unicode 标量值截断，避免切坏中文多字节字符；换行折叠为空格）。
pub fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let normalized: String = text
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    if max_chars == 0 {
        return String::new();
    }
    let char_count = normalized.chars().count();
    if char_count <= max_chars {
        return normalized;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = normalized.chars().take(keep).collect();
    out.push('…');
    out
}

/// 构造 Reveal 失败 Toast 文案。
fn reveal_failed_toast(path: &Path) -> String {
    if is_zh() {
        format!("无法在文件管理器中显示：{}", path.display())
    } else {
        format!("Could not reveal in file manager: {}", path.display())
    }
}

/// 构造「用默认应用打开」失败 Toast 文案。
fn open_failed_toast(path: &Path) -> String {
    if is_zh() {
        format!("无法用默认应用打开：{}", path.display())
    } else {
        format!("Could not open with default app: {}", path.display())
    }
}

/// 渲染回退空状态的居中主体（图标 + 标题 + 百分号解码文件名 + 可选 1 行原因）。
fn fallback_header(
    icon_name: FlintIconName,
    file_name: &str,
    reason_line: Option<&str>,
    colors: &FlintEditColors,
) -> Div {
    let display_name = truncate_single_line(file_name, MAX_FILENAME_CHARS);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .max_w(px(460.))
        .w_full()
        .gap_2()
        .child(
            div()
                .w(px(44.))
                .h(px(44.))
                .mb_1()
                .rounded_full()
                .bg(colors.surface_card)
                .border_1()
                .border_color(colors.border_subtle)
                .flex()
                .items_center()
                .justify_center()
                .text_color(colors.text_secondary)
                .child(icon(icon_name)),
        )
        .child(
            div()
                .w_full()
                .text_size(px(theme::ui_font_size_md()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .text_center()
                .child(fallback_title()),
        )
        .when(!display_name.is_empty(), |d| {
            d.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(theme::ui_font_size()))
                    .text_color(colors.text_secondary)
                    .text_center()
                    .child(SharedString::from(display_name)),
            )
        })
        .when_some(reason_line, |d, reason| {
            d.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .text_center()
                    .child(SharedString::from(reason.to_string())),
            )
        })
}

/// 渲染完整可交互的「无法预览」回退页面（带主/次按钮；按钮经
/// `render_stateful` 带焦点环与 tab_index，Tab 遍历到达与否取决于宿主焦点链）。
///
/// 遵循 MD3 明暗主题，不硬编码背景色，由宿主容器提供 `colors.editor_bg`。
pub fn render_preview_fallback(
    id_prefix: &'static str,
    abs_path: PathBuf,
    reason: PreviewFailureReason,
    extra_detail: Option<String>,
    colors: &FlintEditColors,
    window: &mut Window,
    cx: &mut Context<TabHost>,
) -> AnyElement {
    let file_name = display_filename(&abs_path);
    let reason_line = match extra_detail {
        Some(detail) if !detail.trim().is_empty() => {
            Some(format!("{} · {}", reason.message(), detail.trim()))
        }
        _ => Some(reason.message().to_string()),
    };

    let reveal_id = ElementId::Name(SharedString::from(format!("{id_prefix}-reveal")));
    let open_id = ElementId::Name(SharedString::from(format!("{id_prefix}-open-default")));

    let reveal_path = abs_path.clone();
    let reveal_btn = FlintButton::new(reveal_button_label())
        .variant(ButtonVariant::Primary)
        .size(ButtonSize::Md)
        .icon(FlintIconName::FolderOpen)
        .render_stateful(reveal_id, colors, window, cx)
        .on_click(cx.listener(move |_this, _, _, cx| {
            if !crate::platform::reveal_in_file_manager(&reveal_path) {
                cx.emit(TabHostEvent::Toast(
                    reveal_failed_toast(&reveal_path),
                    super::status_bar::ToastKind::Error,
                ));
            }
        }));

    let open_path = abs_path;
    let open_btn = FlintButton::new(open_default_button_label())
        .variant(ButtonVariant::Secondary)
        .size(ButtonSize::Md)
        .render_stateful(open_id, colors, window, cx)
        .on_click(cx.listener(move |_this, _, _, cx| {
            if !crate::platform::open_with_default_app(&open_path) {
                cx.emit(TabHostEvent::Toast(
                    open_failed_toast(&open_path),
                    super::status_bar::ToastKind::Error,
                ));
            }
        }));

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .items_center()
        .justify_center()
        .px_6()
        .py_6()
        .gap_4()
        .child(fallback_header(
            reason.icon_name(),
            &file_name,
            reason_line.as_deref(),
            colors,
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_2()
                .child(reveal_btn)
                .child(open_btn),
        )
        .into_any_element()
}

/// 供 `img(...).with_fallback(...)` 等无 `&mut Window` 闭包使用的回退视图。
///
/// 视觉与 [`render_preview_fallback`] 完全一致，并通过 `WeakEntity<TabHost>`
/// 把动作失败错误回传 Toast。
pub fn render_preview_fallback_in_closure(
    id_prefix: &'static str,
    abs_path: PathBuf,
    reason: PreviewFailureReason,
    colors: FlintEditColors,
    weak_host: Option<WeakEntity<TabHost>>,
) -> AnyElement {
    let file_name = display_filename(&abs_path);
    let reason_line = reason.message();

    let reveal_path = abs_path.clone();
    let reveal_weak = weak_host.clone();
    let reveal_btn = FlintButton::new(reveal_button_label())
        .variant(ButtonVariant::Primary)
        .size(ButtonSize::Md)
        .icon(FlintIconName::FolderOpen)
        .render(&colors)
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-reveal"
        ))))
        .on_click(move |_, _, cx| {
            if !crate::platform::reveal_in_file_manager(&reveal_path) {
                let message = reveal_failed_toast(&reveal_path);
                if let Some(weak) = &reveal_weak {
                    let _ = weak.update(cx, |_, cx| {
                        cx.emit(TabHostEvent::Toast(
                            message,
                            super::status_bar::ToastKind::Error,
                        ));
                    });
                }
            }
        });

    let open_path = abs_path;
    let open_weak = weak_host;
    let open_btn = FlintButton::new(open_default_button_label())
        .variant(ButtonVariant::Secondary)
        .size(ButtonSize::Md)
        .render(&colors)
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-open-default"
        ))))
        .on_click(move |_, _, cx| {
            if !crate::platform::open_with_default_app(&open_path) {
                let message = open_failed_toast(&open_path);
                if let Some(weak) = &open_weak {
                    let _ = weak.update(cx, |_, cx| {
                        cx.emit(TabHostEvent::Toast(
                            message,
                            super::status_bar::ToastKind::Error,
                        ));
                    });
                }
            }
        });

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .items_center()
        .justify_center()
        .px_6()
        .py_6()
        .gap_4()
        .bg(colors.editor_bg)
        .child(fallback_header(
            reason.icon_name(),
            &file_name,
            Some(reason_line),
            &colors,
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_2()
                .child(reveal_btn)
                .child(open_btn),
        )
        .into_any_element()
}

/// 供 Diff 分栏等纯展示场景使用的无按钮回退提示（不带硬编码背景）。
pub fn render_preview_fallback_compact(
    file_name: &str,
    reason: PreviewFailureReason,
    detail: Option<&str>,
    colors: &FlintEditColors,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .items_center()
        .justify_center()
        .p_4()
        .child(fallback_header(
            reason.icon_name(),
            file_name,
            Some(detail.unwrap_or_else(|| reason.message())),
            colors,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_chinese_utf8_plain_and_invalid_escapes() {
        // 中文 UTF-8 百分号编码。
        assert_eq!(
            percent_decode_filename("%E7%BB%8F%E4%BC%A0%E5%A4%9A%E8%B5%A2.heic"),
            "经传多赢.heic"
        );
        // 小写十六进制同样支持。
        assert_eq!(
            percent_decode_filename("%e4%b8%ad%e6%96%87%20file.png"),
            "中文 file.png"
        );
        // 已是普通文件名保持不变。
        assert_eq!(
            percent_decode_filename("report_2026.pdf"),
            "report_2026.pdf"
        );
        // 非法或不完整的百分号转义原样保留，绝不 panic。
        assert_eq!(percent_decode_filename("100%.bin"), "100%.bin");
        assert_eq!(percent_decode_filename("bad%ZZname%2"), "bad%ZZname%2");
        assert_eq!(
            percent_decode_filename("mix%E4%B8%AD%ZZ.dat"),
            "mix中%ZZ.dat"
        );
        // 无效 UTF-8 字节序列安全保留原串。
        assert_eq!(percent_decode_filename("raw%FF%FE.bin"), "raw%FF%FE.bin");
    }

    #[test]
    fn display_filename_extracts_and_decodes_basename() {
        assert_eq!(
            display_filename(Path::new("/tmp/dir/%E7%BB%8F%E4%BC%A0.heic")),
            "经传.heic"
        );
        assert_eq!(display_filename(Path::new("/tmp/dir/demo.bin")), "demo.bin");
    }

    #[test]
    fn truncate_single_line_handles_utf8_and_newlines() {
        assert_eq!(truncate_single_line("short.png", 20), "short.png");
        assert_eq!(truncate_single_line("a\nb\rc", 10), "a b c");
        let long_zh = "经传多赢图片文件名称测试超长截断";
        let truncated = truncate_single_line(long_zh, 6);
        assert_eq!(truncated.chars().count(), 6);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncated, "经传多赢图…");
    }

    #[test]
    fn classify_heif_failure_maps_all_categories() {
        assert_eq!(
            classify_heif_failure(1024, 10_000, false),
            PreviewFailureReason::UnsupportedType
        );
        assert_eq!(
            classify_heif_failure(20_000, 10_000, true),
            PreviewFailureReason::FileTooLarge
        );
        assert_eq!(
            classify_heif_failure(1024, 10_000, true),
            PreviewFailureReason::DecodeFailed
        );
    }

    #[test]
    fn failure_reason_icons_are_from_registered_set() {
        assert_eq!(
            PreviewFailureReason::ArchiveParseFailed.icon_name(),
            FlintIconName::Archive
        );
        assert_eq!(
            PreviewFailureReason::Binary.icon_name(),
            FlintIconName::FileCode
        );
        assert_eq!(
            PreviewFailureReason::DecodeFailed.icon_name(),
            FlintIconName::File
        );
        assert_eq!(
            PreviewFailureReason::UnsupportedType.icon_name(),
            FlintIconName::File
        );
        assert_eq!(
            PreviewFailureReason::FileTooLarge.icon_name(),
            FlintIconName::File
        );
        assert_eq!(
            PreviewFailureReason::IndexFailed.icon_name(),
            FlintIconName::File
        );
    }

    #[test]
    fn fallback_header_constructs_for_light_and_dark_themes() {
        let dark = FlintEditColors::darcula();
        let light = FlintEditColors::light();
        let _ = fallback_header(
            FlintIconName::File,
            "经传.heic",
            Some(PreviewFailureReason::DecodeFailed.message()),
            &dark,
        );
        let _ = fallback_header(
            FlintIconName::FileCode,
            "app.bin",
            Some(PreviewFailureReason::Binary.message()),
            &light,
        );
    }
}
