//! 超大文本文件的分块只读索引。
//!
//! 5 MiB 以上文件进入大文件降级（关高亮）后仍可编辑；但把
//! 300 MiB 文本整份读入、解码、克隆再塞进编辑器 rope，内存会
//! 膨胀到文件大小的数倍，打开即长时间无响应。因此超过
//! [`HUGE_FILE_BYTES`] 的文件不再建编辑器实体，改走只读分块
//! 视图：后台流式扫描一遍建稀疏行索引（每
//! [`CHECKPOINT_LINES`] 行记一个字节偏移检查点），渲染时按
//! 可视行区间 seek 到最近检查点、只读那一小段。常驻内存与
//! 文件大小无关，只与行数 / [`CHECKPOINT_LINES`] 成正比
//! （400 万行约 1000 个检查点，8 KiB）。
//!
//! 编码只探测文件头样本（64 KiB），不读全文；逐行解码。
//! GBK / Shift_JIS 等多字节编码的续字节不会是 `0x0A`，按字节
//! 切行安全；UTF-16 按码元切行。超长单行只保留前
//! [`MAX_LINE_DISPLAY_BYTES`] 字节展示，其余流式跳过，
//! 一行 300 MiB 也不会把内存打爆。

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use super::encoding::{detect_encoding, EncodingChoice, LargeFileGuard, LineEnding};

/// 超过该体积的文本文件走只读分块视图，不再建编辑器实体。
/// 32 MiB 以下仍可编辑（5 MiB 以上关高亮的降级不变）。
pub const HUGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// 稀疏索引间隔：每这么多行记一个字节偏移检查点。
pub const CHECKPOINT_LINES: usize = 4096;

/// 单行展示上限（字节）。超出部分截断并加省略号。
pub const MAX_LINE_DISPLAY_BYTES: usize = 8192;

const INDEX_CHUNK_BYTES: usize = 1024 * 1024;
const SAMPLE_BYTES: usize = 64 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// 是否应走只读分块视图。
pub fn is_huge_file(byte_len: u64) -> bool {
    byte_len > HUGE_FILE_BYTES
}

/// 超大文本文件的稀疏行索引。
#[derive(Debug, Clone)]
pub struct LargeTextIndex {
    pub byte_len: u64,
    pub line_count: usize,
    /// `checkpoints[i]` 是第 `i * CHECKPOINT_LINES` 行的起始字节偏移。
    pub checkpoints: Vec<u64>,
    pub encoding: EncodingChoice,
    pub line_ending: LineEnding,
    pub has_bom: bool,
    pub bom_len: u64,
    pub longest_line_bytes: usize,
}

impl LargeTextIndex {
    pub fn guard(&self) -> LargeFileGuard {
        LargeFileGuard {
            large_file_mode: true,
            has_overlong_line: self.longest_line_bytes > super::encoding::LARGE_LINE_BYTES,
            byte_len: self.byte_len as usize,
            longest_line_bytes: self.longest_line_bytes,
        }
    }

    fn is_utf16(&self) -> bool {
        matches!(self.encoding.encoding_name(), "UTF-16LE" | "UTF-16BE")
    }
}

/// 只读文件头样本探测编码，返回（编码， 是否有 BOM, BOM 长度）。
/// 打开超大文件时先用它填状态栏，索引建完后再以索引为准。
pub fn probe_encoding(path: &Path) -> io::Result<(EncodingChoice, bool, u64)> {
    let mut file = File::open(path)?;
    let mut sample = vec![0u8; SAMPLE_BYTES];
    let mut filled = 0usize;
    while filled < sample.len() {
        let n = file.read(&mut sample[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    sample.truncate(filled);
    Ok(encoding_from_sample(&sample))
}

fn encoding_from_sample(sample: &[u8]) -> (EncodingChoice, bool, u64) {
    if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return (EncodingChoice::Utf8Bom, true, 3);
    }
    if sample.starts_with(&[0xFF, 0xFE]) {
        return (EncodingChoice::Other("UTF-16LE".to_string()), true, 2);
    }
    if sample.starts_with(&[0xFE, 0xFF]) {
        return (EncodingChoice::Other("UTF-16BE".to_string()), true, 2);
    }
    // 样本可能在多字节字符中间截断：退到最后一个换行再探测，
    // 避免半个字符把 UTF-8 误判成其它编码。无换行时原样探测。
    let probe = if sample.len() >= SAMPLE_BYTES {
        match sample.iter().rposition(|b| *b == b'\n') {
            Some(pos) => &sample[..=pos],
            None => sample,
        }
    } else {
        sample
    };
    (detect_encoding(probe, None).encoding, false, 0)
}

/// 流式扫描全文件建索引。只读不存内容，内存恒定。
/// 应在后台线程调用：300 MiB 顺序扫描约零点几秒（release）。
pub fn build_index(path: &Path) -> io::Result<LargeTextIndex> {
    let byte_len = std::fs::metadata(path)?.len();
    let (encoding, has_bom, bom_len) = probe_encoding(path)?;
    let utf16 = matches!(encoding.encoding_name(), "UTF-16LE" | "UTF-16BE");
    let little_endian = encoding.encoding_name() == "UTF-16LE";

    let mut file = BufReader::with_capacity(INDEX_CHUNK_BYTES, File::open(path)?);
    file.seek(SeekFrom::Start(bom_len))?;

    let mut checkpoints = vec![bom_len];
    let mut line_count = 0usize;
    let mut longest = 0usize;
    let mut current_line_len = 0usize;
    let mut crlf = 0usize;
    let mut lf_only = 0usize;
    let mut prev_was_cr = false;
    let mut pos = bom_len;
    let mut buf = vec![0u8; INDEX_CHUNK_BYTES];
    // UTF-16 跨块的半个码元。
    let mut carry: Option<u8> = None;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if utf16 {
            let mut i = 0usize;
            if let Some(first) = carry.take() {
                let unit = unit_value(first, chunk[0], little_endian);
                scan_unit(
                    unit,
                    pos,
                    &mut line_count,
                    &mut current_line_len,
                    &mut longest,
                    &mut crlf,
                    &mut lf_only,
                    &mut prev_was_cr,
                    &mut checkpoints,
                );
                pos += 2;
                i = 1;
            }
            while i + 1 < chunk.len() {
                let unit = unit_value(chunk[i], chunk[i + 1], little_endian);
                scan_unit(
                    unit,
                    pos,
                    &mut line_count,
                    &mut current_line_len,
                    &mut longest,
                    &mut crlf,
                    &mut lf_only,
                    &mut prev_was_cr,
                    &mut checkpoints,
                );
                pos += 2;
                i += 2;
            }
            if i < chunk.len() {
                carry = Some(chunk[i]);
            }
        } else {
            for &byte in chunk {
                if byte == b'\n' {
                    line_count += 1;
                    let line_len = current_line_len - usize::from(prev_was_cr);
                    longest = longest.max(line_len);
                    if prev_was_cr {
                        crlf += 1;
                    } else {
                        lf_only += 1;
                    }
                    current_line_len = 0;
                    if line_count.is_multiple_of(CHECKPOINT_LINES) {
                        checkpoints.push(pos + 1);
                    }
                } else {
                    current_line_len += 1;
                }
                prev_was_cr = byte == b'\r';
                pos += 1;
            }
        }
    }
    // 末行无换行符时补计一行；以换行结尾则不产生空尾行。
    if current_line_len > 0 {
        line_count += 1;
        longest = longest.max(current_line_len);
    }
    let line_ending = match (crlf, lf_only) {
        (0, _) => LineEnding::Lf,
        (_, 0) => LineEnding::CrLf,
        _ => LineEnding::Mixed,
    };
    Ok(LargeTextIndex {
        byte_len,
        line_count,
        checkpoints,
        encoding,
        line_ending,
        has_bom,
        bom_len,
        longest_line_bytes: longest,
    })
}

fn unit_value(a: u8, b: u8, little_endian: bool) -> u16 {
    if little_endian {
        u16::from_le_bytes([a, b])
    } else {
        u16::from_be_bytes([a, b])
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_unit(
    unit: u16,
    unit_pos: u64,
    line_count: &mut usize,
    current_line_len: &mut usize,
    longest: &mut usize,
    crlf: &mut usize,
    lf_only: &mut usize,
    prev_was_cr: &mut bool,
    checkpoints: &mut Vec<u64>,
) {
    if unit == 0x000A {
        *line_count += 1;
        let line_len = *current_line_len - if *prev_was_cr { 2 } else { 0 };
        *longest = (*longest).max(line_len);
        if *prev_was_cr {
            *crlf += 1;
        } else {
            *lf_only += 1;
        }
        *current_line_len = 0;
        if (*line_count).is_multiple_of(CHECKPOINT_LINES) {
            checkpoints.push(unit_pos + 2);
        }
    } else {
        *current_line_len += 2;
    }
    *prev_was_cr = unit == 0x000D;
}

/// 读取 `range` 内的行（0-based，左闭右开），逐行解码。
/// 只 seek 到最近检查点并流式读到区间末尾；区间外的行不驻留。
/// 超长行截断到 [`MAX_LINE_DISPLAY_BYTES`] 并加省略号。
pub fn read_lines(
    path: &Path,
    index: &LargeTextIndex,
    range: std::ops::Range<usize>,
) -> io::Result<Vec<String>> {
    let start = range.start.min(index.line_count);
    let end = range.end.min(index.line_count);
    if start >= end {
        return Ok(Vec::new());
    }
    let checkpoint_idx = start / CHECKPOINT_LINES;
    let checkpoint_line = checkpoint_idx * CHECKPOINT_LINES;
    let offset = index
        .checkpoints
        .get(checkpoint_idx)
        .copied()
        .unwrap_or(index.bom_len);

    let mut file = BufReader::with_capacity(READ_CHUNK_BYTES, File::open(path)?);
    file.seek(SeekFrom::Start(offset))?;

    let utf16 = index.is_utf16();
    let little_endian = index.encoding.encoding_name() == "UTF-16LE";
    let mut out: Vec<String> = Vec::with_capacity(end - start);
    let mut line_no = checkpoint_line;
    let mut current: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    let mut carry: Option<u8> = None;

    // 把一行原始字节（不含换行符）收进结果；区间外的行直接丢弃。
    macro_rules! finish_line {
        () => {
            if line_no >= start && line_no < end {
                out.push(decode_line(&current, truncated, index));
            }
            current.clear();
            truncated = false;
            line_no += 1;
        };
    }
    macro_rules! push_bytes {
        ($bytes:expr) => {
            if line_no >= start && current.len() < MAX_LINE_DISPLAY_BYTES {
                let room = MAX_LINE_DISPLAY_BYTES - current.len();
                let take = room.min($bytes.len());
                current.extend_from_slice(&$bytes[..take]);
                if take < $bytes.len() {
                    truncated = true;
                }
            } else if line_no >= start && !$bytes.is_empty() {
                truncated = true;
            }
        };
    }

    'outer: loop {
        if line_no >= end {
            break;
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if utf16 {
            let mut i = 0usize;
            if let Some(first) = carry.take() {
                let pair = [first, chunk[0]];
                if unit_value(pair[0], pair[1], little_endian) == 0x000A {
                    finish_line!();
                    if line_no >= end {
                        break 'outer;
                    }
                } else {
                    push_bytes!(&pair);
                }
                i = 1;
            }
            while i + 1 < chunk.len() {
                let pair = [chunk[i], chunk[i + 1]];
                if unit_value(pair[0], pair[1], little_endian) == 0x000A {
                    finish_line!();
                    if line_no >= end {
                        break 'outer;
                    }
                } else {
                    push_bytes!(&pair);
                }
                i += 2;
            }
            if i < chunk.len() {
                carry = Some(chunk[i]);
            }
        } else {
            let mut rest = chunk;
            while let Some(nl) = rest.iter().position(|b| *b == b'\n') {
                push_bytes!(&rest[..nl]);
                finish_line!();
                if line_no >= end {
                    break 'outer;
                }
                rest = &rest[nl + 1..];
            }
            push_bytes!(rest);
        }
    }
    // 末行无换行符：文件读完且还欠区间内的行时补上。
    if line_no < end && line_no >= start && (!current.is_empty() || truncated) {
        out.push(decode_line(&current, truncated, index));
    }
    Ok(out)
}

fn decode_line(bytes: &[u8], truncated: bool, index: &LargeTextIndex) -> String {
    // 去掉 CRLF 的 CR。
    let body = if index.is_utf16() {
        let cr: &[u8] = if index.encoding.encoding_name() == "UTF-16LE" {
            &[0x0D, 0x00]
        } else {
            &[0x00, 0x0D]
        };
        bytes.strip_suffix(cr).unwrap_or(bytes)
    } else {
        bytes.strip_suffix(b"\r").unwrap_or(bytes)
    };
    let enc = encoding_rs::Encoding::for_label(index.encoding.encoding_name().as_bytes())
        .unwrap_or(encoding_rs::UTF_8);
    let (cow, _, _) = enc.decode(body);
    if truncated {
        format!("{cow} …")
    } else {
        cow.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("flint-large-{}-{name}", std::process::id()));
        let mut f = File::create(&path).unwrap();
        f.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn huge_threshold_is_strictly_above_32_mib() {
        assert!(!is_huge_file(HUGE_FILE_BYTES));
        assert!(is_huge_file(HUGE_FILE_BYTES + 1));
        assert!(!is_huge_file(300 * 1024));
        assert!(is_huge_file(300 * 1024 * 1024));
    }

    #[test]
    fn index_counts_lines_and_reads_ranges() {
        let mut text = String::new();
        for i in 0..10_000 {
            text.push_str(&format!("line-{i}\n"));
        }
        text.push_str("tail-without-newline");
        let path = write_temp("lines.txt", text.as_bytes());
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 10_001);
        assert_eq!(index.checkpoints.len(), 3, "0 / 4096 / 8192 三个检查点");
        assert_eq!(index.line_ending, LineEnding::Lf);

        assert_eq!(
            read_lines(&path, &index, 0..3).unwrap(),
            ["line-0", "line-1", "line-2"]
        );
        assert_eq!(
            read_lines(&path, &index, 4095..4098).unwrap(),
            ["line-4095", "line-4096", "line-4097"],
            "跨检查点区间"
        );
        assert_eq!(
            read_lines(&path, &index, 9999..10_001).unwrap(),
            ["line-9999", "tail-without-newline"],
            "末行无换行"
        );
        assert!(read_lines(&path, &index, 10_001..10_010)
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn crlf_lines_decode_without_cr() {
        let path = write_temp("crlf.txt", b"alpha\r\nbeta\r\ngamma\r\n");
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 3);
        assert_eq!(index.line_ending, LineEnding::CrLf);
        assert_eq!(
            read_lines(&path, &index, 0..3).unwrap(),
            ["alpha", "beta", "gamma"]
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gbk_lines_decode_per_line() {
        // 「中文」GBK + LF + 「日志」GBK + LF，重复到样本可判定。
        let mut bytes = Vec::new();
        for _ in 0..2000 {
            bytes.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4, b'\n']);
            bytes.extend_from_slice(&[0xC8, 0xD5, 0xD6, 0xBE, b'\n']);
        }
        let path = write_temp("gbk.txt", &bytes);
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 4000);
        assert!(!index.encoding.is_utf8_family());
        assert_eq!(read_lines(&path, &index, 0..2).unwrap(), ["中文", "日志"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn utf16le_bom_lines() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "甲\r\n乙\n丙".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let path = write_temp("utf16.txt", &bytes);
        let index = build_index(&path).unwrap();
        assert!(index.has_bom);
        assert_eq!(index.line_count, 3);
        assert_eq!(read_lines(&path, &index, 0..3).unwrap(), ["甲", "乙", "丙"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn overlong_line_is_capped_not_loaded_whole() {
        let mut bytes = vec![b'x'; MAX_LINE_DISPLAY_BYTES * 4];
        bytes.push(b'\n');
        bytes.extend_from_slice(b"next\n");
        let path = write_temp("long.txt", &bytes);
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 2);
        assert!(index.guard().has_overlong_line);
        let lines = read_lines(&path, &index, 0..2).unwrap();
        assert!(lines[0].ends_with('…'));
        assert!(lines[0].len() <= MAX_LINE_DISPLAY_BYTES + 4);
        assert_eq!(lines[1], "next");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn empty_and_newline_only() {
        let path = write_temp("empty.txt", b"");
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 0);
        assert!(read_lines(&path, &index, 0..10).unwrap().is_empty());
        let _ = std::fs::remove_file(&path);

        let path = write_temp("nl.txt", b"\n\n");
        let index = build_index(&path).unwrap();
        assert_eq!(index.line_count, 2);
        assert_eq!(read_lines(&path, &index, 0..2).unwrap(), ["", ""]);
        let _ = std::fs::remove_file(path);
    }
}
