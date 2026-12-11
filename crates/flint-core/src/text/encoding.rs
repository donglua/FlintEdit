//! 编码与换行符探测，以及大文件保护。
//!
//! 设计要点：区分「以指定编码重新打开」（Reopen，只改解码方式，不动磁盘）
//! 与「转换并保存」（Convert，用新编码写盘）。两者的区别直接决定是否会
//! 静默改坏用户文件，因此 [`EncodingChoice`] 把探测结果与用户显式选择分开表达。

use serde::{Deserialize, Serialize};

/// 大文件阈值：超过该字节数进入 `LargeFileMode`。
pub const LARGE_FILE_BYTES: usize = 5 * 1024 * 1024;
/// 单行阈值：超过该字节数视为 minified 内容（典型压缩 JS）。
pub const LARGE_LINE_BYTES: usize = 10_000;

/// 换行符风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    /// 文件中同时存在两种换行符。
    Mixed,
}

impl LineEnding {
    /// 实际写盘时使用的分隔符。`Mixed` 按 `LF` 处理。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CrLf => "\r\n",
            Self::Lf | Self::Mixed => "\n",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
            Self::Mixed => "Mixed",
        }
    }
}

/// 编码选择。
///
/// - `Utf8` / `Utf8Bom`：无需转换。
/// - `Other(label)`：由 `chardetng` 推测，`label` 是 `encoding_rs` 的编码名。
/// - `UserForced(label)`：用户在状态栏显式指定，探测结果被覆盖。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncodingChoice {
    Utf8,
    Utf8Bom,
    /// 探测得到的编码（未经用户确认）。
    Other(String),
    /// 用户显式指定。
    UserForced(String),
}

impl EncodingChoice {
    /// 交给 `encoding_rs` 的编码名；UTF-8 系列返回 `"utf-8"`。
    pub fn encoding_name(&self) -> &str {
        match self {
            Self::Utf8 | Self::Utf8Bom => "utf-8",
            Self::Other(name) | Self::UserForced(name) => name,
        }
    }

    pub fn is_utf8_family(&self) -> bool {
        matches!(self, Self::Utf8 | Self::Utf8Bom)
    }

    /// 状态栏展示用文案。
    pub fn label(&self) -> String {
        match self {
            Self::Utf8 => "UTF-8".to_string(),
            Self::Utf8Bom => "UTF-8 with BOM".to_string(),
            Self::Other(name) => format!("{name}（探测）"),
            Self::UserForced(name) => format!("{name}（手动）"),
        }
    }
}

/// 大文件保护状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFileGuard {
    /// 是否进入纯文本安全模式（禁用高亮与字符级 Diff）。
    pub large_file_mode: bool,
    /// 是否存在超长行。
    pub has_overlong_line: bool,
    /// 文件字节数。
    pub byte_len: usize,
    /// 最长一行的字节数。
    pub longest_line_bytes: usize,
}

impl LargeFileGuard {
    /// 是否需要关闭语法高亮与字符级 Diff。
    pub fn should_disable_rich_features(&self) -> bool {
        self.large_file_mode || self.has_overlong_line
    }
}

/// 解码后的文本与其元信息。
#[derive(Debug, Clone)]
pub struct DecodedText {
    /// 归一化后的文本：换行符统一为 `\n`，BOM 已剥离。
    /// 写盘时由 [`Self::line_ending`] 与 [`Self::has_bom`] 还原。
    pub text: String,
    pub encoding: EncodingChoice,
    pub line_ending: LineEnding,
    pub has_bom: bool,
    pub guard: LargeFileGuard,
    /// 解码过程中是否出现过替换字符（说明编码猜测可能有误）。
    pub had_errors: bool,
}

impl DecodedText {
    /// 按原始编码、换行符与 BOM 设置还原为字节，用于无损写回。
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.text.len() + 3);
        let enc = encoding_rs::Encoding::for_label(self.encoding.encoding_name().as_bytes())
            .unwrap_or(encoding_rs::UTF_8);

        if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
            if self.has_bom {
                if enc == encoding_rs::UTF_16LE {
                    out.extend_from_slice(&[0xFF, 0xFE]);
                } else {
                    out.extend_from_slice(&[0xFE, 0xFF]);
                }
            }
            let normalized = restore_line_ending_str(&self.text, self.line_ending);
            for unit in normalized.encode_utf16() {
                if enc == encoding_rs::UTF_16LE {
                    out.extend_from_slice(&unit.to_le_bytes());
                } else {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
            }
            return out;
        }

        if self.has_bom && enc == encoding_rs::UTF_8 {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }

        let converted: Vec<u8> = if enc == encoding_rs::UTF_8 {
            self.text.clone().into_bytes()
        } else {
            let (bytes, _, _) = enc.encode(&self.text);
            bytes.into_owned()
        };

        // 归一化的 `\n` 还原为目标换行符。
        match self.line_ending {
            LineEnding::Lf | LineEnding::Mixed => out.extend_from_slice(&converted),
            LineEnding::CrLf => {
                // 按字节把 `\n` 替换为 `\r\n`。GBK 与 UTF-8 的续字节均 ≥ 0x80，
                // 不会与 `0x0A` 冲突，因此该替换对多字节编码同样安全。
                for byte in &converted {
                    if *byte == b'\n' {
                        out.extend_from_slice(b"\r\n");
                    } else {
                        out.push(*byte);
                    }
                }
            }
        }

        out
    }
}

fn restore_line_ending_str(text: &str, ending: LineEnding) -> std::borrow::Cow<'_, str> {
    match ending {
        LineEnding::CrLf => std::borrow::Cow::Owned(text.replace('\n', "\r\n")),
        LineEnding::Lf | LineEnding::Mixed => std::borrow::Cow::Borrowed(text),
    }
}

/// 统计换行符风格与最长行长度。
fn analyze_newlines(bytes: &[u8]) -> (LineEnding, usize) {
    let mut crlf = 0usize;
    let mut lf_only = 0usize;
    let mut current_line = 0usize;
    let mut longest = 0usize;

    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                longest = longest.max(current_line);
                current_line = 0;
                i += 2;
                continue;
            }
            b'\n' => {
                lf_only += 1;
                longest = longest.max(current_line);
                current_line = 0;
            }
            _ => current_line += 1,
        }
        i += 1;
    }
    longest = longest.max(current_line);

    let ending = match (crlf, lf_only) {
        (0, _) => LineEnding::Lf,
        (_, 0) => LineEnding::CrLf,
        _ => LineEnding::Mixed,
    };
    (ending, longest)
}

/// 探测编码并解码字节。
///
/// `forced` 非空时跳过探测，直接按用户指定的编码名解码。
pub fn detect_encoding(bytes: &[u8], forced: Option<&str>) -> DecodedText {
    // 用户强制指定优先。
    if let Some(name) = forced {
        let enc = encoding_rs::Encoding::for_label(name.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        let (has_bom, body) = strip_matching_bom(bytes, enc);
        let (cow, _, had_errors) = enc.decode(body);
        let (line_ending, longest_line_bytes) = if is_utf16(enc) {
            analyze_newlines(cow.as_bytes())
        } else {
            analyze_newlines(body)
        };
        return DecodedText {
            text: normalize_newlines(&cow),
            encoding: EncodingChoice::UserForced(enc.name().to_string()),
            line_ending,
            has_bom,
            guard: make_guard(bytes.len(), longest_line_bytes),
            had_errors,
        };
    }

    // 先识别显式 BOM（UTF-8 / UTF-16LE / UTF-16BE）。
    // chardetng 文档明确说明它不处理 BOM，需先由 encoding_rs::Encoding::for_bom 分流。
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let body = &bytes[bom_len..];
        let (cow, _, had_errors) = enc.decode(body);
        let (line_ending, longest_line_bytes) = if is_utf16(enc) {
            analyze_newlines(cow.as_bytes())
        } else {
            analyze_newlines(body)
        };
        let choice = if enc == encoding_rs::UTF_8 {
            EncodingChoice::Utf8Bom
        } else {
            EncodingChoice::Other(enc.name().to_string())
        };
        return DecodedText {
            text: normalize_newlines(&cow),
            encoding: choice,
            line_ending,
            has_bom: true,
            guard: make_guard(bytes.len(), longest_line_bytes),
            had_errors,
        };
    }

    let (line_ending, longest_line_bytes) = analyze_newlines(bytes);
    let guard = make_guard(bytes.len(), longest_line_bytes);

    // 纯 ASCII / 合法 UTF-8 直接走 UTF-8，避免 chardetng 误判短样本。
    if let Ok(text) = std::str::from_utf8(bytes) {
        return DecodedText {
            text: normalize_newlines(text),
            encoding: EncodingChoice::Utf8,
            line_ending,
            has_bom: false,
            guard,
            had_errors: false,
        };
    }

    // 非 UTF-8：交给 chardetng 推测。
    // 禁用 ISO-2022-JP：该编码会把普通 ASCII 文本误判成日文，对代码文件有害。
    let mut detector =
        chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let guessed = detector.guess(None, chardetng::Utf8Detection::Allow);
    let (cow, _, had_errors) = guessed.decode(bytes);

    DecodedText {
        text: normalize_newlines(&cow),
        encoding: EncodingChoice::Other(guessed.name().to_string()),
        line_ending,
        has_bom: false,
        guard,
        had_errors,
    }
}

fn is_utf16(enc: &'static encoding_rs::Encoding) -> bool {
    enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE
}

fn strip_matching_bom<'a>(
    bytes: &'a [u8],
    enc: &'static encoding_rs::Encoding,
) -> (bool, &'a [u8]) {
    if enc == encoding_rs::UTF_8 && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (true, &bytes[3..])
    } else if (enc == encoding_rs::UTF_16LE && bytes.starts_with(&[0xFF, 0xFE]))
        || (enc == encoding_rs::UTF_16BE && bytes.starts_with(&[0xFE, 0xFF]))
    {
        (true, &bytes[2..])
    } else {
        (false, bytes)
    }
}

fn make_guard(byte_len: usize, longest_line_bytes: usize) -> LargeFileGuard {
    LargeFileGuard {
        large_file_mode: byte_len > LARGE_FILE_BYTES,
        has_overlong_line: longest_line_bytes > LARGE_LINE_BYTES,
        byte_len,
        longest_line_bytes,
    }
}

/// 把 CRLF / CR 统一为 LF，便于编辑器内部处理。
fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ascii_is_utf8_lf() {
        let d = detect_encoding(b"alpha\nbeta\n", None);
        assert_eq!(d.encoding, EncodingChoice::Utf8);
        assert_eq!(d.line_ending, LineEnding::Lf);
        assert!(!d.has_bom);
        assert!(!d.guard.should_disable_rich_features());
        assert_eq!(d.text, "alpha\nbeta\n");
    }

    #[test]
    fn detects_crlf_and_roundtrips() {
        let src = b"alpha\r\nbeta\r\n";
        let d = detect_encoding(src, None);
        assert_eq!(d.line_ending, LineEnding::CrLf);
        assert_eq!(d.text, "alpha\nbeta\n");
        assert_eq!(d.encode(), src.to_vec(), "CRLF 必须无损往返");
    }

    #[test]
    fn detects_mixed_line_endings() {
        let d = detect_encoding(b"a\nb\r\nc\n", None);
        assert_eq!(d.line_ending, LineEnding::Mixed);
    }

    #[test]
    fn strips_and_restores_utf8_bom() {
        let mut src = vec![0xEF, 0xBB, 0xBF];
        src.extend_from_slice("中文\n".as_bytes());
        let d = detect_encoding(&src, None);
        assert_eq!(d.encoding, EncodingChoice::Utf8Bom);
        assert!(d.has_bom);
        assert_eq!(d.text, "中文\n");
        assert_eq!(d.encode(), src, "BOM 必须保留");
    }

    #[test]
    fn detects_gbk_chinese() {
        // "中文" 的 GBK 编码。
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4, b'\n'];
        let d = detect_encoding(&gbk, None);
        assert!(!d.encoding.is_utf8_family(), "应识别为非 UTF-8");
        assert_eq!(d.text.trim_end(), "中文");
    }

    #[test]
    fn forced_encoding_overrides_detection() {
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        let d = detect_encoding(&gbk, Some("gbk"));
        assert!(matches!(d.encoding, EncodingChoice::UserForced(_)));
        assert_eq!(d.text, "中文");
        assert!(d.encoding.label().contains("手动"));
    }

    #[test]
    fn flags_overlong_line() {
        let mut src = vec![b'x'; LARGE_LINE_BYTES + 10];
        src.push(b'\n');
        let d = detect_encoding(&src, None);
        assert!(d.guard.has_overlong_line);
        assert!(d.guard.should_disable_rich_features());
    }

    #[test]
    fn gbk_encode_roundtrip() {
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        let d = detect_encoding(&gbk, None);
        let re = d.encode();
        // 回写应能再次被识别为同一段中文。
        let d2 = detect_encoding(&re, Some(d.encoding.encoding_name()));
        assert_eq!(d2.text, d.text);
    }

    #[test]
    fn lone_cr_is_normalized() {
        let d = detect_encoding(b"a\rb", None);
        assert_eq!(d.text, "a\nb");
    }

    #[test]
    fn utf16le_bom_crlf_roundtrips() {
        let mut src = vec![0xFFu8, 0xFE];
        for unit in "alpha\r\n中文\r\n".encode_utf16() {
            src.extend_from_slice(&unit.to_le_bytes());
        }
        let d = detect_encoding(&src, None);
        assert_eq!(d.encoding.encoding_name(), "UTF-16LE");
        assert_eq!(d.line_ending, LineEnding::CrLf);
        assert!(d.has_bom);
        assert_eq!(d.text, "alpha\n中文\n");
        assert_eq!(d.encode(), src, "UTF-16LE BOM + CRLF 必须无损往返");
    }

    #[test]
    fn utf16be_bom_roundtrips() {
        let mut src = vec![0xFEu8, 0xFF];
        for unit in "hello\n世界".encode_utf16() {
            src.extend_from_slice(&unit.to_be_bytes());
        }
        let d = detect_encoding(&src, None);
        assert_eq!(d.encoding.encoding_name(), "UTF-16BE");
        assert_eq!(d.line_ending, LineEnding::Lf);
        assert!(d.has_bom);
        assert_eq!(d.encode(), src);
    }

    #[test]
    fn user_forced_utf8_preserves_bom() {
        let mut src = vec![0xEF, 0xBB, 0xBF];
        src.extend_from_slice("正文\n".as_bytes());
        let d = detect_encoding(&src, Some("utf-8"));
        assert!(d.has_bom);
        assert_eq!(d.encode(), src);
    }
}
