//! 二进制文件识别、格式探测与十六进制预览。
//!
//! 只做文件头魔数判定与有界预览，不解析完整格式：信息卡与
//! Diff 对比需要的是「这是什么、多大、头字节长什么样」，
//! 完整解析超出编辑器职责。探测不到已知魔数时按通用二进制展示，
//! 不编造格式名。

use crate::image::{probe_image, ImageInfo};

/// 十六进制预览的字节上限（16 字节一行，共 32 行）。
pub const HEX_PREVIEW_BYTES: usize = 512;
/// 图片 Diff 对比保留完整字节的上限，超过只展示信息。
pub const IMAGE_COMPARE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// 内容是否应按二进制处理：前 8 KiB 内含 NUL 字节。
/// 与 git 的二进制判定口径一致，避免同一文件在编辑器与
/// Diff 两处判定不同。
pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|b| *b == 0)
}

/// 已知二进制格式（按文件头魔数判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryFormat {
    Elf,
    MachO,
    Pe,
    Zip,
    Pdf,
    Wasm,
    JavaClass,
    Archive,
    Gzip,
    Xz,
    Sqlite,
    /// 超大文本：Diff 不整算，只展示信息卡（不是二进制内容）。
    LargeText,
    Unknown,
}

impl BinaryFormat {
    pub fn label(self) -> &'static str {
        match self {
            BinaryFormat::Elf => "ELF",
            BinaryFormat::MachO => "Mach-O",
            BinaryFormat::Pe => "PE/COFF",
            BinaryFormat::Zip => "ZIP",
            BinaryFormat::Pdf => "PDF",
            BinaryFormat::Wasm => "WebAssembly",
            BinaryFormat::JavaClass => "Java class",
            BinaryFormat::Archive => "ar archive",
            BinaryFormat::Gzip => "gzip",
            BinaryFormat::Xz => "XZ",
            BinaryFormat::Sqlite => "SQLite",
            BinaryFormat::LargeText => "大文本",
            BinaryFormat::Unknown => "二进制",
        }
    }
}

pub fn probe_binary_format(bytes: &[u8]) -> BinaryFormat {
    if bytes.starts_with(b"\x7fELF") {
        BinaryFormat::Elf
    } else if bytes.starts_with(&[0xFE, 0xED, 0xFA, 0xCE])
        || bytes.starts_with(&[0xCE, 0xFA, 0xED, 0xFE])
        || bytes.starts_with(&[0xFE, 0xED, 0xFA, 0xCF])
        || bytes.starts_with(&[0xCF, 0xFA, 0xED, 0xFE])
        || bytes.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE])
        || bytes.starts_with(&[0xBE, 0xBA, 0xFE, 0xCA])
    {
        // Java class 与 Mach-O fat 共用 CAFEBABE 魔数，靠后续
        // 版本字段区分不可靠；class 文件的次版本/主版本紧随其后，
        // fat 头是架构数。两者都少见，按 Mach-O 归类并在标签上
        // 不做区分承诺时容易误导，因此 CAFEBABE 单独走 class 判定：
        // 主版本（偏移 6..8）落在常见范围 45..=70 视为 class。
        if bytes.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE]) && bytes.len() >= 8 {
            let major = u16::from_be_bytes([bytes[6], bytes[7]]);
            if (45..=70).contains(&major) {
                return BinaryFormat::JavaClass;
            }
        }
        BinaryFormat::MachO
    } else if bytes.starts_with(b"MZ") {
        BinaryFormat::Pe
    } else if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
    {
        BinaryFormat::Zip
    } else if bytes.starts_with(b"%PDF-") {
        BinaryFormat::Pdf
    } else if bytes.starts_with(b"\0asm") {
        BinaryFormat::Wasm
    } else if bytes.starts_with(b"!<arch>\n") {
        BinaryFormat::Archive
    } else if bytes.starts_with(&[0x1F, 0x8B]) {
        BinaryFormat::Gzip
    } else if bytes.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        BinaryFormat::Xz
    } else if bytes.starts_with(b"SQLite format 3\0") {
        BinaryFormat::Sqlite
    } else {
        BinaryFormat::Unknown
    }
}

/// 十六进制预览行：`00000000  7f 45 4c 46 ...  |.ELF...|`。
/// 最多取前 [`HEX_PREVIEW_BYTES`] 字节。
pub fn hex_preview(bytes: &[u8]) -> Vec<String> {
    let shown = &bytes[..bytes.len().min(HEX_PREVIEW_BYTES)];
    shown
        .chunks(16)
        .enumerate()
        .map(|(row, chunk)| {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let ascii: String = chunk
                .iter()
                .map(|b| {
                    if (0x20..0x7F).contains(b) {
                        *b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            format!("{:08x}  {:<47}  |{}|", row * 16, hex.join(" "), ascii)
        })
        .collect()
}

/// 二进制信息卡数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryCard {
    pub format: BinaryFormat,
    pub byte_len: u64,
    pub hex_lines: Vec<String>,
    /// 内容超过预览上限时为真，UI 标注截断。
    pub truncated: bool,
}

impl BinaryCard {
    pub fn from_bytes(bytes: &[u8], byte_len: u64) -> Self {
        Self {
            format: probe_binary_format(bytes),
            byte_len,
            hex_lines: hex_preview(bytes),
            truncated: byte_len as usize > HEX_PREVIEW_BYTES,
        }
    }
}

/// Diff 二进制对比的一侧。`bytes` 仅在图片且未超上限时保留，
/// 供图片对比渲染；其余情况只留信息与十六进制预览。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinarySide {
    pub card: BinaryCard,
    pub image: Option<ImageInfo>,
    pub image_bytes: Option<Vec<u8>>,
}

impl BinarySide {
    /// 只用文件头构造信息卡（超大文件 Diff 用）：不保留全文。
    pub fn from_head(head: &[u8], byte_len: u64, format: BinaryFormat) -> Self {
        Self {
            card: BinaryCard {
                format,
                byte_len,
                hex_lines: hex_preview(head),
                truncated: byte_len as usize > HEX_PREVIEW_BYTES,
            },
            image: None,
            image_bytes: None,
        }
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let byte_len = bytes.len() as u64;
        let image = probe_image(&bytes);
        let image_bytes =
            (image.is_some() && bytes.len() <= IMAGE_COMPARE_MAX_BYTES).then_some(bytes.clone());
        Self {
            card: BinaryCard::from_bytes(&bytes, byte_len),
            image,
            image_bytes,
        }
    }
}

/// Diff 二进制对比：旧侧与新侧，任一侧可缺失（新增/删除文件）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BinaryCompare {
    pub old: Option<BinarySide>,
    pub new: Option<BinarySide>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_detection_by_nul() {
        assert!(is_binary_bytes(b"abc\0def"));
        assert!(!is_binary_bytes("纯文本\n".as_bytes()));
        assert!(!is_binary_bytes(b""));
    }

    #[test]
    fn format_probe_by_magic() {
        assert_eq!(probe_binary_format(b"\x7fELF\x02"), BinaryFormat::Elf);
        assert_eq!(probe_binary_format(b"MZ\x90\x00"), BinaryFormat::Pe);
        assert_eq!(probe_binary_format(b"PK\x03\x04"), BinaryFormat::Zip);
        assert_eq!(probe_binary_format(b"%PDF-1.7"), BinaryFormat::Pdf);
        assert_eq!(probe_binary_format(b"\0asm\x01"), BinaryFormat::Wasm);
        assert_eq!(
            probe_binary_format(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61]),
            BinaryFormat::JavaClass
        );
        assert_eq!(probe_binary_format(b"hello"), BinaryFormat::Unknown);
    }

    #[test]
    fn hex_preview_is_capped_and_formatted() {
        let bytes: Vec<u8> = (0..600u32).map(|i| (i % 256) as u8).collect();
        let lines = hex_preview(&bytes);
        assert_eq!(lines.len(), HEX_PREVIEW_BYTES / 16);
        assert!(lines[0].starts_with("00000000  00 01 02"));
        let card = BinaryCard::from_bytes(&bytes, 600);
        assert!(card.truncated);
    }

    #[test]
    fn image_side_keeps_bytes() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&4u32.to_be_bytes());
        png.extend_from_slice(&2u32.to_be_bytes());
        let side = BinarySide::from_bytes(png);
        assert!(side.image.is_some());
        assert!(side.image_bytes.is_some());
        let plain = BinarySide::from_bytes(b"\x7fELF".to_vec());
        assert!(plain.image_bytes.is_none());
    }
}
