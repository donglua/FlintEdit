//! JAR / APK / AAR / ZIP 归档预览：中央目录解析与有界条目读取。
//!
//! 只做只读预览，不解包落盘：
//! - ZIP 中央目录（含 ZIP64 基本支持）手写解析，条目数、
//!   中央目录大小、单条目读取都有上限，畸形输入返回错误不 panic。
//! - 条目内容仅支持 stored（0）与 deflate（8）；deflate 走
//!   `flate2` 的纯 Rust 后端（已在依赖树中，不引入 C 库）。
//! - 路径穿越条目（`../`、绝对路径、盘符）只标记不读取：
//!   预览本身不落盘，但拒绝读取能让上层在展示与后续任何
//!   提取动作上保持同一口径。
//! - APK 摘要解析二进制 `AndroidManifest.xml`（AXML 字符串池 +
//!   元素/属性块）与 `classes*.dex` 的类描述符；JAR 摘要解析
//!   `META-INF/MANIFEST.MF`；AAR 本身是 ZIP 结构，摘要取文本
//!   `AndroidManifest.xml` 的包名与 `classes.jar` / `res/` /
//!   `jni/` 概况。解析失败时摘要字段留空，不阻断条目列表展示。

use std::fmt;
use std::io::{Read, Seek, SeekFrom};

/// 中央目录最多保留的条目数。超出部分不再解析，
/// [`Archive::entries_truncated`] 置真供 UI 标注。
pub const MAX_ENTRIES: usize = 100_000;
/// 中央目录字节上限（防伪造 EOCD 指向超大区域）。
pub const MAX_CENTRAL_DIR_BYTES: u64 = 256 * 1024 * 1024;
/// 文本条目预览的字节上限。
pub const TEXT_PREVIEW_BYTES: usize = 64 * 1024;
/// AXML / MANIFEST.MF 摘要读取的字节上限。
pub const SUMMARY_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// 单个 dex 为类列表读取的字节上限；超出只报条目大小不列类。
pub const DEX_ENTRY_BYTES: usize = 64 * 1024 * 1024;
/// 摘要里最多保留的类描述符数（总数另行计数）。
pub const MAX_LISTED_CLASSES: usize = 500;
/// 摘要里最多保留的权限数。
pub const MAX_LISTED_PERMISSIONS: usize = 200;

/// 归档类型（按扩展名判定，内容仍按 ZIP 结构校验）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Jar,
    Apk,
    Aar,
    Zip,
}

impl ArchiveKind {
    pub fn label(self) -> &'static str {
        match self {
            ArchiveKind::Jar => "JAR",
            ArchiveKind::Apk => "APK",
            ArchiveKind::Aar => "AAR",
            ArchiveKind::Zip => "ZIP",
        }
    }
}

/// 路径是否为可预览归档（jar/apk/aar/zip，大小写不敏感）。
pub fn archive_kind_for_path(path: &str) -> Option<ArchiveKind> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "jar" => Some(ArchiveKind::Jar),
        "apk" => Some(ArchiveKind::Apk),
        "aar" => Some(ArchiveKind::Aar),
        "zip" => Some(ArchiveKind::Zip),
        _ => None,
    }
}

pub fn is_archive_path(path: &str) -> bool {
    archive_kind_for_path(path).is_some()
}

/// 归档解析/读取错误。文案面向 UI 展示，保持简短。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveError {
    /// 不是 ZIP 结构（无 EOCD 或签名不符）。
    NotZip,
    /// 结构声称的偏移/长度超出文件（截断或伪造）。
    Truncated,
    /// 多卷（分卷）归档不支持。
    MultiDisk,
    /// 条目压缩方法不支持（仅 stored/deflate）。
    UnsupportedMethod(u16),
    /// 条目已加密。
    Encrypted,
    /// 条目名含路径穿越，拒绝读取。
    UnsafePath,
    /// 底层 IO 错误（消息透传）。
    Io(String),
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArchiveError::NotZip => write!(f, "not a ZIP archive"),
            ArchiveError::Truncated => write!(f, "archive is truncated or corrupt"),
            ArchiveError::MultiDisk => write!(f, "multi-disk archives are not supported"),
            ArchiveError::UnsupportedMethod(m) => {
                write!(f, "unsupported compression method {m}")
            }
            ArchiveError::Encrypted => write!(f, "entry is encrypted"),
            ArchiveError::UnsafePath => write!(f, "entry path escapes the archive root"),
            ArchiveError::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<std::io::Error> for ArchiveError {
    fn from(e: std::io::Error) -> Self {
        ArchiveError::Io(e.to_string())
    }
}

pub type ArchiveResult<T> = Result<T, ArchiveError>;

/// 中央目录中的一个条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub name: String,
    pub size: u64,
    pub compressed_size: u64,
    pub is_dir: bool,
    pub method: u16,
    /// 条目名含路径穿越（`..` 段、绝对路径、盘符、反斜杠段）。
    pub unsafe_path: bool,
    local_header_offset: u64,
    flags: u16,
}

/// 解析后的归档（仅中央目录，不含条目内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub entries: Vec<ArchiveEntry>,
    /// 条目总数超过 [`MAX_ENTRIES`] 时为真（只保留前段）。
    pub entries_truncated: bool,
    /// 中央目录声明的条目总数。
    pub total_entries: u64,
}

fn rd_u16(b: &[u8], off: usize) -> ArchiveResult<u16> {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or(ArchiveError::Truncated)
}

fn rd_u32(b: &[u8], off: usize) -> ArchiveResult<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(ArchiveError::Truncated)
}

fn rd_u64(b: &[u8], off: usize) -> ArchiveResult<u64> {
    b.get(off..off + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
        .ok_or(ArchiveError::Truncated)
}

/// 条目名是否含路径穿越：绝对路径、盘符、`..` 段（含反斜杠分隔）。
pub fn is_unsafe_entry_name(name: &str) -> bool {
    if name.starts_with('/') || name.starts_with('\\') {
        return true;
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return true;
    }
    name.split(['/', '\\']).any(|seg| seg == "..")
}

/// 从可 Seek 的读取器解析中央目录。`file_len` 为文件总长，
/// 所有偏移都对它做边界校验；只读尾部与中央目录区域，
/// 不把整个归档读进内存（APK 可达数百 MB）。
pub fn parse_archive<R: Read + Seek>(reader: &mut R, file_len: u64) -> ArchiveResult<Archive> {
    if file_len < 22 {
        return Err(ArchiveError::NotZip);
    }
    // EOCD 在文件尾部：22 字节定长 + 最多 65535 字节注释。
    let tail_len = file_len.min(22 + 65_535);
    let tail_start = file_len - tail_len;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len as usize];
    reader.read_exact(&mut tail)?;

    // 从尾部反向找 EOCD 签名，且注释长度必须与剩余字节吻合，
    // 避免注释内容里恰好含签名时误认。
    let mut eocd: Option<usize> = None;
    if tail.len() >= 22 {
        for i in (0..=tail.len() - 22).rev() {
            if &tail[i..i + 4] == b"PK\x05\x06" {
                let comment_len = rd_u16(&tail, i + 20)? as usize;
                if i + 22 + comment_len == tail.len() {
                    eocd = Some(i);
                    break;
                }
            }
        }
    }
    let eocd = eocd.ok_or(ArchiveError::NotZip)?;
    let disk = rd_u16(&tail, eocd + 4)?;
    let cd_disk = rd_u16(&tail, eocd + 6)?;
    if disk != 0 || cd_disk != 0 {
        return Err(ArchiveError::MultiDisk);
    }
    let mut total_entries = rd_u16(&tail, eocd + 10)? as u64;
    let mut cd_size = rd_u32(&tail, eocd + 12)? as u64;
    let mut cd_offset = rd_u32(&tail, eocd + 16)? as u64;

    // ZIP64：任一字段为哨兵值时，真实值在 ZIP64 EOCD 记录里，
    // 其定位器（20 字节）紧贴在普通 EOCD 之前。
    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        let eocd_abs = tail_start + eocd as u64;
        if eocd_abs < 20 {
            return Err(ArchiveError::Truncated);
        }
        reader.seek(SeekFrom::Start(eocd_abs - 20))?;
        let mut locator = [0u8; 20];
        reader.read_exact(&mut locator)?;
        if &locator[0..4] != b"PK\x06\x07" {
            return Err(ArchiveError::Truncated);
        }
        if rd_u32(&locator, 4)? != 0 {
            return Err(ArchiveError::MultiDisk);
        }
        let zip64_offset = rd_u64(&locator, 8)?;
        if zip64_offset
            .checked_add(56)
            .is_none_or(|end| end > file_len)
        {
            return Err(ArchiveError::Truncated);
        }
        reader.seek(SeekFrom::Start(zip64_offset))?;
        let mut record = [0u8; 56];
        reader.read_exact(&mut record)?;
        if &record[0..4] != b"PK\x06\x06" {
            return Err(ArchiveError::Truncated);
        }
        total_entries = rd_u64(&record, 32)?;
        cd_size = rd_u64(&record, 40)?;
        cd_offset = rd_u64(&record, 48)?;
    }

    if cd_size > MAX_CENTRAL_DIR_BYTES
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(ArchiveError::Truncated);
    }
    reader.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size as usize];
    reader.read_exact(&mut cd)?;

    let keep = total_entries.min(MAX_ENTRIES as u64) as usize;
    let mut entries = Vec::with_capacity(keep.min(4096));
    let mut pos = 0usize;
    for _ in 0..keep {
        if cd.get(pos..pos + 4) != Some(b"PK\x01\x02".as_slice()) {
            return Err(ArchiveError::Truncated);
        }
        let flags = rd_u16(&cd, pos + 8)?;
        let method = rd_u16(&cd, pos + 10)?;
        let mut compressed_size = rd_u32(&cd, pos + 20)? as u64;
        let mut size = rd_u32(&cd, pos + 24)? as u64;
        let name_len = rd_u16(&cd, pos + 28)? as usize;
        let extra_len = rd_u16(&cd, pos + 30)? as usize;
        let comment_len = rd_u16(&cd, pos + 32)? as usize;
        let mut local_header_offset = rd_u32(&cd, pos + 42)? as u64;
        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or(ArchiveError::Truncated)?;
        let extra_end = name_end
            .checked_add(extra_len)
            .ok_or(ArchiveError::Truncated)?;
        let next = extra_end
            .checked_add(comment_len)
            .ok_or(ArchiveError::Truncated)?;
        let name_bytes = cd
            .get(name_start..name_end)
            .ok_or(ArchiveError::Truncated)?;
        // 未置 UTF-8 标志（bit 11）的旧归档按 CP437 编码；
        // 这里用 lossy 解码兜底，ASCII 部分不受影响。
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        // ZIP64 扩展字段（0x0001）：仅当对应定长字段为哨兵值时
        // 才按 size、compressed、offset、disk 的顺序出现。
        if size == 0xFFFF_FFFF
            || compressed_size == 0xFFFF_FFFF
            || local_header_offset == 0xFFFF_FFFF
        {
            let extra = cd.get(name_end..extra_end).ok_or(ArchiveError::Truncated)?;
            let mut epos = 0usize;
            while epos + 4 <= extra.len() {
                let tag = rd_u16(extra, epos)?;
                let len = rd_u16(extra, epos + 2)? as usize;
                let body = extra
                    .get(epos + 4..epos + 4 + len)
                    .ok_or(ArchiveError::Truncated)?;
                if tag == 0x0001 {
                    let mut bpos = 0usize;
                    if size == 0xFFFF_FFFF {
                        size = rd_u64(body, bpos)?;
                        bpos += 8;
                    }
                    if compressed_size == 0xFFFF_FFFF {
                        compressed_size = rd_u64(body, bpos)?;
                        bpos += 8;
                    }
                    if local_header_offset == 0xFFFF_FFFF {
                        local_header_offset = rd_u64(body, bpos)?;
                    }
                }
                epos += 4 + len;
            }
        }
        if local_header_offset >= file_len && total_entries > 0 {
            // 本地头偏移越界的条目保留展示但不可读；
            // 读取时再报错，避免一条坏记录拖垮整个列表。
        }
        let is_dir = name.ends_with('/');
        let unsafe_path = is_unsafe_entry_name(&name);
        entries.push(ArchiveEntry {
            name,
            size,
            compressed_size,
            is_dir,
            method,
            unsafe_path,
            local_header_offset,
            flags,
        });
        pos = next;
    }

    Ok(Archive {
        entries_truncated: total_entries > MAX_ENTRIES as u64,
        entries,
        total_entries,
    })
}

/// 字节切片便捷入口（测试与小文件）。
pub fn parse_archive_bytes(bytes: &[u8]) -> ArchiveResult<Archive> {
    let mut cursor = std::io::Cursor::new(bytes);
    parse_archive(&mut cursor, bytes.len() as u64)
}

/// 一次有界读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRead {
    pub bytes: Vec<u8>,
    /// 条目内容超过上限、只返回前段时为真。
    pub truncated: bool,
}

impl Archive {
    /// 按完整条目名查找下标。
    pub fn find(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }

    /// 有界读取一个条目：最多返回 `cap` 字节。
    ///
    /// 只 Seek 到条目数据区并流式解压，不读整个归档；
    /// `cap` 之外的数据不解压（zip bomb 的解压量被 cap 钳住）。
    pub fn read_entry<R: Read + Seek>(
        &self,
        reader: &mut R,
        file_len: u64,
        index: usize,
        cap: usize,
    ) -> ArchiveResult<EntryRead> {
        let entry = self.entries.get(index).ok_or(ArchiveError::Truncated)?;
        if entry.unsafe_path {
            return Err(ArchiveError::UnsafePath);
        }
        if entry.flags & 0x1 != 0 {
            return Err(ArchiveError::Encrypted);
        }
        if !matches!(entry.method, 0 | 8) {
            return Err(ArchiveError::UnsupportedMethod(entry.method));
        }
        // 本地头：30 字节定长 + 文件名 + 扩展字段，长度与
        // 中央目录可能不同，必须以本地头为准定位数据区。
        if entry
            .local_header_offset
            .checked_add(30)
            .is_none_or(|end| end > file_len)
        {
            return Err(ArchiveError::Truncated);
        }
        reader.seek(SeekFrom::Start(entry.local_header_offset))?;
        let mut header = [0u8; 30];
        reader.read_exact(&mut header)?;
        if &header[0..4] != b"PK\x03\x04" {
            return Err(ArchiveError::Truncated);
        }
        let name_len = rd_u16(&header, 26)? as u64;
        let extra_len = rd_u16(&header, 28)? as u64;
        let data_start = entry
            .local_header_offset
            .checked_add(30 + name_len + extra_len)
            .ok_or(ArchiveError::Truncated)?;
        if data_start
            .checked_add(entry.compressed_size)
            .is_none_or(|end| end > file_len)
        {
            return Err(ArchiveError::Truncated);
        }
        reader.seek(SeekFrom::Start(data_start))?;
        let limited = reader.take(entry.compressed_size);
        let mut out = Vec::new();
        let want = cap.saturating_add(1) as u64;
        match entry.method {
            0 => {
                limited.take(want).read_to_end(&mut out)?;
            }
            _ => {
                let mut decoder = flate2::read::DeflateDecoder::new(limited);
                // 解压错误（数据损坏）按截断/损坏归类，不透传细节。
                decoder
                    .by_ref()
                    .take(want)
                    .read_to_end(&mut out)
                    .map_err(|_| ArchiveError::Truncated)?;
            }
        }
        let truncated = out.len() > cap || entry.size > cap as u64;
        out.truncate(cap);
        Ok(EntryRead {
            bytes: out,
            truncated,
        })
    }

    /// 字节切片便捷入口。
    pub fn read_entry_bytes(
        &self,
        bytes: &[u8],
        index: usize,
        cap: usize,
    ) -> ArchiveResult<EntryRead> {
        let mut cursor = std::io::Cursor::new(bytes);
        self.read_entry(&mut cursor, bytes.len() as u64, index, cap)
    }
}

/// 条目名是否按文本预览（扩展名白名单 + 常见无扩展名文本）。
pub fn is_text_entry_name(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    if matches!(
        base,
        "MANIFEST.MF" | "LICENSE" | "NOTICE" | "README" | "CHANGELOG" | "Makefile" | "Dockerfile"
    ) {
        return true;
    }
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "xml"
            | "json"
            | "properties"
            | "yml"
            | "yaml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "html"
            | "htm"
            | "css"
            | "js"
            | "ts"
            | "java"
            | "kt"
            | "kts"
            | "gradle"
            | "pro"
            | "mf"
            | "sf"
            | "rsa"
            | "dsa"
            | "ec"
            | "pem"
            | "sh"
            | "bat"
            | "csv"
            | "tsv"
            | "sql"
            | "py"
            | "rb"
            | "go"
            | "rs"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "swift"
            | "m"
            | "mm"
            | "plist"
            | "gitignore"
            | "version"
            | "kotlin_module"
    )
}

/// 文本预览解码：含 NUL 视为二进制返回 `None`；
/// UTF-8 容错（非法序列以替换字符展示，不整段拒绝）。
pub fn decode_text_preview(bytes: &[u8]) -> Option<String> {
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

// ---------------------------------------------------------------------------
// JAR 摘要
// ---------------------------------------------------------------------------

/// JAR 摘要：MANIFEST.MF 主属性与类/签名概况。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JarSummary {
    /// MANIFEST.MF 主段属性（保持文件顺序）。
    pub manifest_attrs: Vec<(String, String)>,
    pub class_count: usize,
    /// `META-INF/` 下的签名文件（.SF/.RSA/.DSA/.EC）。
    pub signature_files: Vec<String>,
}

/// 解析 MANIFEST.MF：`Key: Value` 行，续行以单个空格开头；
/// 空行结束主段，其后为 per-entry 段，摘要只取主段。
pub fn parse_manifest_mf(text: &str) -> Vec<(String, String)> {
    let mut attrs: Vec<(String, String)> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            break;
        }
        if let Some(cont) = line.strip_prefix(' ') {
            if let Some((_, value)) = attrs.last_mut() {
                value.push_str(cont);
            }
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            attrs.push((
                key.trim().to_string(),
                value
                    .strip_prefix(' ')
                    .unwrap_or(value)
                    .trim_end()
                    .to_string(),
            ));
        }
    }
    attrs
}

impl Archive {
    /// JAR 摘要。MANIFEST.MF 缺失/不可读时属性为空，计数照常。
    pub fn jar_summary<R: Read + Seek>(&self, reader: &mut R, file_len: u64) -> JarSummary {
        let mut summary = JarSummary {
            class_count: self
                .entries
                .iter()
                .filter(|e| e.name.ends_with(".class"))
                .count(),
            signature_files: self
                .entries
                .iter()
                .filter(|e| {
                    e.name.starts_with("META-INF/")
                        && matches!(
                            e.name
                                .rsplit('.')
                                .next()
                                .map(str::to_ascii_uppercase)
                                .as_deref(),
                            Some("SF" | "RSA" | "DSA" | "EC")
                        )
                })
                .map(|e| e.name.clone())
                .collect(),
            ..JarSummary::default()
        };
        if let Some(idx) = self.find("META-INF/MANIFEST.MF") {
            if let Ok(read) = self.read_entry(reader, file_len, idx, SUMMARY_ENTRY_BYTES) {
                if let Some(text) = decode_text_preview(&read.bytes) {
                    summary.manifest_attrs = parse_manifest_mf(&text);
                }
            }
        }
        summary
    }
}

// ---------------------------------------------------------------------------
// AAR 摘要：文本清单 + classes.jar / res / jni 概况
// ---------------------------------------------------------------------------

/// AAR 摘要。AAR 是 ZIP 结构，条目预览与 ZIP 共用同一路径；
/// 摘要只补充 Android 库特有的概况，不解开内嵌 `classes.jar`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AarSummary {
    /// 文本 `AndroidManifest.xml` 的 `package` 属性。
    pub package: Option<String>,
    /// 根目录 `classes.jar` 的未压缩大小；缺失为 `None`。
    pub classes_jar_size: Option<u64>,
    /// `res/` 下文件条目数（不含目录条目）。
    pub resource_count: usize,
    /// `jni/<abi>/*.so` 条目名。
    pub native_libs: Vec<String>,
    /// 是否带根目录 `R.txt`。
    pub has_r_txt: bool,
}

/// 从 AAR 文本清单取 `<manifest ... package="...">`。
/// 只在 manifest 开始标签内找属性，避免误取其它元素的同名属性；
/// 值为空或含空白/尖括号时视为无效。
pub fn parse_aar_manifest_package(text: &str) -> Option<String> {
    let start = text.find("<manifest")?;
    let tag = &text[start..];
    let tag = &tag[..tag.find('>')?];
    let mut rest = tag;
    while let Some(pos) = rest.find("package") {
        let after = &rest[pos + "package".len()..];
        // 属性名前必须是空白，避免匹配到 data-package 之类。
        let boundary_ok = pos == 0
            || rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        if boundary_ok {
            if let Some(value) = after.trim_start().strip_prefix('=') {
                let value = value.trim_start();
                let quote = value.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let value = &value[quote.len_utf8()..];
                    let end = value.find(quote)?;
                    let package = value[..end].trim();
                    if !package.is_empty()
                        && !package
                            .chars()
                            .any(|c| c.is_whitespace() || c == '<' || c == '>')
                    {
                        return Some(package.to_string());
                    }
                    return None;
                }
            }
        }
        rest = after;
    }
    None
}

impl Archive {
    /// AAR 摘要。清单缺失/不可读时包名为空，计数照常。
    pub fn aar_summary<R: Read + Seek>(&self, reader: &mut R, file_len: u64) -> AarSummary {
        let package = self.find("AndroidManifest.xml").and_then(|idx| {
            let read = self
                .read_entry(reader, file_len, idx, SUMMARY_ENTRY_BYTES)
                .ok()?;
            let text = decode_text_preview(&read.bytes)?;
            parse_aar_manifest_package(&text)
        });
        AarSummary {
            package,
            classes_jar_size: self
                .entries
                .iter()
                .find(|e| e.name == "classes.jar" && !e.is_dir)
                .map(|e| e.size),
            resource_count: self
                .entries
                .iter()
                .filter(|e| e.name.starts_with("res/") && !e.is_dir)
                .count(),
            native_libs: self
                .entries
                .iter()
                .filter(|e| e.name.starts_with("jni/") && e.name.ends_with(".so") && !e.is_dir)
                .map(|e| e.name.clone())
                .collect(),
            has_r_txt: self.entries.iter().any(|e| e.name == "R.txt" && !e.is_dir),
        }
    }
}

// ---------------------------------------------------------------------------
// APK 摘要：AXML + dex
// ---------------------------------------------------------------------------

/// 二进制 AndroidManifest.xml 摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AndroidManifest {
    pub package: Option<String>,
    pub version_code: Option<i64>,
    pub version_name: Option<String>,
    pub min_sdk: Option<i64>,
    pub target_sdk: Option<i64>,
    pub permissions: Vec<String>,
    pub activities: usize,
    pub services: usize,
    pub receivers: usize,
    pub providers: usize,
}

/// 一个 dex 的类列表摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DexSummary {
    pub name: String,
    pub class_count: usize,
    /// 前 [`MAX_LISTED_CLASSES`] 个类描述符（如 `Lcom/example/Main;`）。
    pub classes: Vec<String>,
    /// dex 过大未读取或解析失败时为真（此时 class_count 为 0）。
    pub unreadable: bool,
}

/// APK 摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApkSummary {
    pub manifest: Option<AndroidManifest>,
    pub dexes: Vec<DexSummary>,
    /// `lib/<abi>/*.so` 条目名。
    pub native_libs: Vec<String>,
}

impl Archive {
    /// APK 摘要：清单、dex 类列表、native 库列表。
    pub fn apk_summary<R: Read + Seek>(&self, reader: &mut R, file_len: u64) -> ApkSummary {
        let manifest = self.find("AndroidManifest.xml").and_then(|idx| {
            let read = self
                .read_entry(reader, file_len, idx, SUMMARY_ENTRY_BYTES)
                .ok()?;
            parse_axml(&read.bytes)
        });
        let mut dexes = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            let base = entry.name.rsplit('/').next().unwrap_or(&entry.name);
            let is_dex = base == "classes.dex"
                || (base.starts_with("classes")
                    && base.ends_with(".dex")
                    && base[7..base.len() - 4].chars().all(|c| c.is_ascii_digit())
                    && base.len() > 11);
            if !is_dex || entry.name.contains('/') {
                continue;
            }
            let summary = match self.read_entry(reader, file_len, idx, DEX_ENTRY_BYTES) {
                Ok(read) if !read.truncated => match parse_dex_classes(&read.bytes) {
                    Some((count, classes)) => DexSummary {
                        name: entry.name.clone(),
                        class_count: count,
                        classes,
                        unreadable: false,
                    },
                    None => DexSummary {
                        name: entry.name.clone(),
                        class_count: 0,
                        classes: Vec::new(),
                        unreadable: true,
                    },
                },
                _ => DexSummary {
                    name: entry.name.clone(),
                    class_count: 0,
                    classes: Vec::new(),
                    unreadable: true,
                },
            };
            dexes.push(summary);
        }
        dexes.sort_by(|a, b| a.name.cmp(&b.name));
        let native_libs = self
            .entries
            .iter()
            .filter(|e| e.name.starts_with("lib/") && e.name.ends_with(".so"))
            .map(|e| e.name.clone())
            .collect();
        ApkSummary {
            manifest,
            dexes,
            native_libs,
        }
    }
}

// --- AXML -------------------------------------------------------------------

const AXML_STRING_POOL: u16 = 0x0001;
const AXML_RESOURCE_MAP: u16 = 0x0180;
const AXML_START_ELEMENT: u16 = 0x0102;

// android 属性资源 ID（属性名缺失时靠它识别）。
const ATTR_NAME: u32 = 0x0101_0003;
const ATTR_MIN_SDK: u32 = 0x0101_020c;
const ATTR_VERSION_CODE: u32 = 0x0101_021b;
const ATTR_VERSION_NAME: u32 = 0x0101_021c;
const ATTR_TARGET_SDK: u32 = 0x0101_0270;

struct StringPool {
    strings: Vec<String>,
}

impl StringPool {
    fn get(&self, index: u32) -> Option<&str> {
        if index == 0xFFFF_FFFF {
            return None;
        }
        self.strings.get(index as usize).map(String::as_str)
    }
}

fn parse_string_pool(chunk: &[u8]) -> Option<StringPool> {
    // ResStringPool_header: type(2) headerSize(2) size(4)
    // stringCount(4) styleCount(4) flags(4) stringsStart(4) stylesStart(4)
    let count = rd_u32(chunk, 8).ok()? as usize;
    let flags = rd_u32(chunk, 16).ok()?;
    let strings_start = rd_u32(chunk, 20).ok()? as usize;
    let utf8 = flags & 0x100 != 0;
    if count > 1_000_000 {
        return None;
    }
    let mut strings = Vec::with_capacity(count.min(4096));
    for i in 0..count {
        let offset = rd_u32(chunk, 28 + i * 4).ok()? as usize;
        let start = strings_start.checked_add(offset)?;
        let s = if utf8 {
            axml_utf8_string(chunk, start)?
        } else {
            axml_utf16_string(chunk, start)?
        };
        strings.push(s);
    }
    Some(StringPool { strings })
}

/// UTF-8 字符串池条目：字符数、字节数各为 1–2 字节变长编码，
/// 随后是字节内容与 NUL 结尾。
fn axml_utf8_string(chunk: &[u8], mut pos: usize) -> Option<String> {
    let read_len = |chunk: &[u8], pos: &mut usize| -> Option<usize> {
        let first = *chunk.get(*pos)?;
        *pos += 1;
        if first & 0x80 != 0 {
            let second = *chunk.get(*pos)?;
            *pos += 1;
            Some((((first & 0x7F) as usize) << 8) | second as usize)
        } else {
            Some(first as usize)
        }
    };
    let _char_len = read_len(chunk, &mut pos)?;
    let byte_len = read_len(chunk, &mut pos)?;
    let bytes = chunk.get(pos..pos.checked_add(byte_len)?)?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// UTF-16 字符串池条目：长度为 1–2 个 u16（高位续读），
/// 随后是 UTF-16LE 内容与 NUL 结尾。
fn axml_utf16_string(chunk: &[u8], mut pos: usize) -> Option<String> {
    let first = rd_u16(chunk, pos).ok()? as usize;
    pos += 2;
    let len = if first & 0x8000 != 0 {
        let second = rd_u16(chunk, pos).ok()? as usize;
        pos += 2;
        ((first & 0x7FFF) << 16) | second
    } else {
        first
    };
    if len > 1_000_000 {
        return None;
    }
    let mut units = Vec::with_capacity(len.min(4096));
    for i in 0..len {
        units.push(rd_u16(chunk, pos + i * 2).ok()?);
    }
    Some(String::from_utf16_lossy(&units))
}

/// 属性值：字符串或整数（布尔/引用等不进摘要）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrValue {
    Str(String),
    Int(i64),
}

/// 解析二进制 AndroidManifest.xml。任何结构异常返回 `None`
/// （摘要缺失），不 panic、不部分编造。
pub fn parse_axml(bytes: &[u8]) -> Option<AndroidManifest> {
    // 文件头：type 0x0003、headerSize 8、size。
    if rd_u16(bytes, 0).ok()? != 0x0003 || rd_u16(bytes, 2).ok()? < 8 {
        return None;
    }
    let mut pool: Option<StringPool> = None;
    let mut resource_map: Vec<u32> = Vec::new();
    let mut manifest = AndroidManifest::default();
    let mut saw_manifest = false;

    let mut pos = 8usize;
    while pos + 8 <= bytes.len() {
        let chunk_type = rd_u16(bytes, pos).ok()?;
        let header_size = rd_u16(bytes, pos + 2).ok()? as usize;
        let chunk_size = rd_u32(bytes, pos + 4).ok()? as usize;
        if chunk_size < 8 || header_size < 8 || pos.checked_add(chunk_size)? > bytes.len() {
            break;
        }
        let chunk = &bytes[pos..pos + chunk_size];
        match chunk_type {
            AXML_STRING_POOL => {
                pool = parse_string_pool(chunk);
            }
            AXML_RESOURCE_MAP => {
                resource_map = (0..(chunk_size.saturating_sub(8)) / 4)
                    .filter_map(|i| rd_u32(chunk, 8 + i * 4).ok())
                    .collect();
            }
            AXML_START_ELEMENT => {
                if let Some(pool) = &pool {
                    parse_axml_element(
                        chunk,
                        pool,
                        &resource_map,
                        &mut manifest,
                        &mut saw_manifest,
                    );
                }
            }
            _ => {}
        }
        pos += chunk_size;
    }
    saw_manifest.then_some(manifest)
}

fn parse_axml_element(
    chunk: &[u8],
    pool: &StringPool,
    resource_map: &[u32],
    manifest: &mut AndroidManifest,
    saw_manifest: &mut bool,
) {
    // ResXMLTree_node(16) + attrExt: ns(4) name(4)
    // attributeStart(2) attributeSize(2) attributeCount(2) ...
    let Ok(name_idx) = rd_u32(chunk, 20) else {
        return;
    };
    let Some(element) = pool.get(name_idx) else {
        return;
    };
    let element = element.to_string();
    let Ok(attr_start) = rd_u16(chunk, 24) else {
        return;
    };
    let Ok(attr_size) = rd_u16(chunk, 26) else {
        return;
    };
    let Ok(attr_count) = rd_u16(chunk, 28) else {
        return;
    };
    if attr_size < 20 {
        return;
    }
    // 属性区相对 attrExt 起点（chunk 内偏移 16）。
    let attrs_base = 16 + attr_start as usize;

    let attr = |want_name: &str, want_res: u32| -> Option<AttrValue> {
        for i in 0..attr_count as usize {
            let base = attrs_base + i * attr_size as usize;
            let name_idx = rd_u32(chunk, base + 4).ok()?;
            let name = pool.get(name_idx).unwrap_or("");
            let res_id = resource_map.get(name_idx as usize).copied().unwrap_or(0);
            if name != want_name && res_id != want_res {
                continue;
            }
            let raw_idx = rd_u32(chunk, base + 8).ok()?;
            if let Some(raw) = pool.get(raw_idx) {
                return Some(AttrValue::Str(raw.to_string()));
            }
            // Res_value: size(2) res0(1) dataType(1) data(4)
            let data_type = *chunk.get(base + 15)?;
            let data = rd_u32(chunk, base + 16).ok()?;
            return match data_type {
                0x03 => pool.get(data).map(|s| AttrValue::Str(s.to_string())),
                0x10 | 0x11 => Some(AttrValue::Int(data as i32 as i64)),
                0x12 => Some(AttrValue::Int(i64::from(data != 0))),
                _ => None,
            };
        }
        None
    };
    let as_string = |v: Option<AttrValue>| match v {
        Some(AttrValue::Str(s)) => Some(s),
        Some(AttrValue::Int(n)) => Some(n.to_string()),
        None => None,
    };
    let as_int = |v: Option<AttrValue>| match v {
        Some(AttrValue::Int(n)) => Some(n),
        Some(AttrValue::Str(s)) => s.trim().parse().ok(),
        None => None,
    };

    match element.as_str() {
        "manifest" => {
            *saw_manifest = true;
            manifest.package = as_string(attr("package", 0));
            manifest.version_code = as_int(attr("versionCode", ATTR_VERSION_CODE));
            manifest.version_name = as_string(attr("versionName", ATTR_VERSION_NAME));
        }
        "uses-sdk" => {
            manifest.min_sdk = as_int(attr("minSdkVersion", ATTR_MIN_SDK));
            manifest.target_sdk = as_int(attr("targetSdkVersion", ATTR_TARGET_SDK));
        }
        "uses-permission" | "uses-permission-sdk-23" | "uses-permission-sdk-m" => {
            if manifest.permissions.len() < MAX_LISTED_PERMISSIONS {
                if let Some(name) = as_string(attr("name", ATTR_NAME)) {
                    manifest.permissions.push(name);
                }
            }
        }
        "activity" | "activity-alias" => manifest.activities += 1,
        "service" => manifest.services += 1,
        "receiver" => manifest.receivers += 1,
        "provider" => manifest.providers += 1,
        _ => {}
    }
}

// --- dex --------------------------------------------------------------------

/// 解析 dex 类描述符：返回（类总数，前段描述符列表）。
/// 结构异常返回 `None`。
pub fn parse_dex_classes(bytes: &[u8]) -> Option<(usize, Vec<String>)> {
    if bytes.len() < 112 || !bytes.starts_with(b"dex\n") {
        return None;
    }
    let string_ids_size = rd_u32(bytes, 56).ok()? as usize;
    let string_ids_off = rd_u32(bytes, 60).ok()? as usize;
    let type_ids_size = rd_u32(bytes, 64).ok()? as usize;
    let type_ids_off = rd_u32(bytes, 68).ok()? as usize;
    let class_defs_size = rd_u32(bytes, 96).ok()? as usize;
    let class_defs_off = rd_u32(bytes, 100).ok()? as usize;
    // 三张表必须完整落在文件内（checked 乘法防溢出伪造）。
    let table_ok = |off: usize, count: usize, item: usize| {
        count
            .checked_mul(item)
            .and_then(|len| off.checked_add(len))
            .is_some_and(|end| end <= bytes.len())
    };
    if !table_ok(string_ids_off, string_ids_size, 4)
        || !table_ok(type_ids_off, type_ids_size, 4)
        || !table_ok(class_defs_off, class_defs_size, 32)
    {
        return None;
    }

    let dex_string = |index: usize| -> Option<String> {
        if index >= string_ids_size {
            return None;
        }
        let offset = rd_u32(bytes, string_ids_off + index * 4).ok()? as usize;
        // MUTF-8：uleb128 字符数 + NUL 结尾字节串。
        let mut pos = offset;
        loop {
            let byte = *bytes.get(pos)?;
            pos += 1;
            if byte & 0x80 == 0 {
                break;
            }
            if pos - offset > 5 {
                return None;
            }
        }
        let start = pos;
        while pos < bytes.len() && bytes[pos] != 0 {
            pos += 1;
            if pos - start > 65_536 {
                return None;
            }
        }
        Some(String::from_utf8_lossy(&bytes[start..pos]).into_owned())
    };

    let mut classes = Vec::new();
    for i in 0..class_defs_size.min(MAX_LISTED_CLASSES) {
        let class_idx = rd_u32(bytes, class_defs_off + i * 32).ok()? as usize;
        if class_idx >= type_ids_size {
            continue;
        }
        let descriptor_idx = rd_u32(bytes, type_ids_off + class_idx * 4).ok()? as usize;
        if let Some(descriptor) = dex_string(descriptor_idx) {
            classes.push(descriptor);
        }
    }
    Some((class_defs_size, classes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 构造 ZIP：entries 为 (名, 方法, 原始数据)。deflate 用
    /// flate2 真压缩；CRC 置 0（解析器不校验，结构其余字段真实）。
    fn build_zip(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        build_zip_impl(entries, false)
    }

    fn build_zip_impl(entries: &[(&str, u16, &[u8])], zip64: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, method, data) in entries {
            let compressed = if *method == 8 {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(data).unwrap();
                enc.finish().unwrap()
            } else {
                data.to_vec()
            };
            let local_offset = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0x800u16.to_le_bytes()); // UTF-8 flag
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0u16.to_le_bytes()); // date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            if zip64 {
                out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            } else {
                out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            }
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            let local_extra: Vec<u8> = if zip64 {
                let mut e = Vec::new();
                e.extend_from_slice(&0x0001u16.to_le_bytes());
                e.extend_from_slice(&16u16.to_le_bytes());
                e.extend_from_slice(&(data.len() as u64).to_le_bytes());
                e.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
                e
            } else {
                Vec::new()
            };
            out.extend_from_slice(&(local_extra.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&local_extra);
            out.extend_from_slice(&compressed);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&45u16.to_le_bytes()); // version made by
            central.extend_from_slice(&45u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0x800u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            if zip64 {
                central.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                central.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            } else {
                central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
                central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            }
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            let central_extra: Vec<u8> = if zip64 {
                let mut e = Vec::new();
                e.extend_from_slice(&0x0001u16.to_le_bytes());
                e.extend_from_slice(&24u16.to_le_bytes());
                e.extend_from_slice(&(data.len() as u64).to_le_bytes());
                e.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
                e.extend_from_slice(&(local_offset as u64).to_le_bytes());
                e
            } else {
                Vec::new()
            };
            central.extend_from_slice(&(central_extra.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            if zip64 {
                central.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            } else {
                central.extend_from_slice(&local_offset.to_le_bytes());
            }
            central.extend_from_slice(name.as_bytes());
            central.extend_from_slice(&central_extra);
        }
        let cd_offset = out.len() as u64;
        let cd_size = central.len() as u64;
        out.extend_from_slice(&central);
        if zip64 {
            let zip64_offset = out.len() as u64;
            out.extend_from_slice(b"PK\x06\x06");
            out.extend_from_slice(&44u64.to_le_bytes()); // record size - 12
            out.extend_from_slice(&45u16.to_le_bytes());
            out.extend_from_slice(&45u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // disk
            out.extend_from_slice(&0u32.to_le_bytes()); // cd disk
            out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
            out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_offset.to_le_bytes());
            out.extend_from_slice(b"PK\x06\x07");
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&zip64_offset.to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes()); // total disks
            out.extend_from_slice(b"PK\x05\x06");
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            out.extend_from_slice(b"PK\x05\x06");
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&(cd_size as u32).to_le_bytes());
            out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        out
    }

    #[test]
    fn archive_path_kinds() {
        assert_eq!(archive_kind_for_path("a/b.jar"), Some(ArchiveKind::Jar));
        assert_eq!(archive_kind_for_path("app.APK"), Some(ArchiveKind::Apk));
        assert_eq!(archive_kind_for_path("lib.AAR"), Some(ArchiveKind::Aar));
        assert_eq!(archive_kind_for_path("x.zip"), Some(ArchiveKind::Zip));
        assert_eq!(archive_kind_for_path("x.tar.gz"), None);
        assert_eq!(archive_kind_for_path(".jar"), None);
        assert_eq!(archive_kind_for_path("jar"), None);
    }

    #[test]
    fn stored_and_deflate_entries_roundtrip() {
        let big = "hello archive\n".repeat(500);
        let zip = build_zip(&[
            (
                "META-INF/MANIFEST.MF",
                8,
                b"Manifest-Version: 1.0\nMain-Class: com.example.Main\n",
            ),
            (
                "com/example/Main.class",
                0,
                b"\xca\xfe\xba\xbe\x00\x00\x00\x3d",
            ),
            ("docs/", 0, b""),
            ("docs/readme.txt", 8, big.as_bytes()),
        ]);
        let archive = parse_archive_bytes(&zip).expect("parse");
        assert_eq!(archive.total_entries, 4);
        assert!(!archive.entries_truncated);
        assert!(archive.entries[2].is_dir);
        let manifest = archive
            .read_entry_bytes(&zip, 0, TEXT_PREVIEW_BYTES)
            .unwrap();
        assert!(String::from_utf8_lossy(&manifest.bytes).contains("Main-Class"));
        let readme = archive.read_entry_bytes(&zip, 3, 100).unwrap();
        assert_eq!(readme.bytes.len(), 100);
        assert!(readme.truncated);
        let full = archive
            .read_entry_bytes(&zip, 3, TEXT_PREVIEW_BYTES)
            .unwrap();
        assert_eq!(full.bytes, big.as_bytes());
        assert!(!full.truncated);
    }

    #[test]
    fn zip64_central_directory() {
        let zip = build_zip_impl(&[("a.txt", 8, b"zip64 payload")], true);
        let archive = parse_archive_bytes(&zip).expect("zip64 parse");
        assert_eq!(archive.entries.len(), 1);
        assert_eq!(archive.entries[0].size, 13);
        let read = archive.read_entry_bytes(&zip, 0, 1024).unwrap();
        assert_eq!(read.bytes, b"zip64 payload");
    }

    #[test]
    fn malformed_inputs_error_not_panic() {
        assert_eq!(parse_archive_bytes(b""), Err(ArchiveError::NotZip));
        assert_eq!(
            parse_archive_bytes(b"not a zip at all, plain text"),
            Err(ArchiveError::NotZip)
        );
        let zip = build_zip(&[("a.txt", 0, b"data")]);
        // 截断：中央目录/EOCD 缺失。
        assert!(parse_archive_bytes(&zip[..zip.len() / 2]).is_err());
        // 篡改 EOCD 的中央目录偏移到越界。
        let mut bad = zip.clone();
        let n = bad.len();
        bad[n - 6..n - 2].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
        assert_eq!(parse_archive_bytes(&bad), Err(ArchiveError::Truncated));
        // 随机字节不 panic。
        let noise: Vec<u8> = (0..4096u32).map(|i| (i * 37 % 256) as u8).collect();
        let _ = parse_archive_bytes(&noise);
    }

    #[test]
    fn unsafe_paths_flagged_and_unreadable() {
        let zip = build_zip(&[
            ("../escape.txt", 0, b"x"),
            ("/abs.txt", 0, b"x"),
            ("ok/nested.txt", 0, b"fine"),
            ("a/../../b.txt", 0, b"x"),
        ]);
        let archive = parse_archive_bytes(&zip).unwrap();
        assert!(archive.entries[0].unsafe_path);
        assert!(archive.entries[1].unsafe_path);
        assert!(!archive.entries[2].unsafe_path);
        assert!(archive.entries[3].unsafe_path);
        assert_eq!(
            archive.read_entry_bytes(&zip, 0, 16),
            Err(ArchiveError::UnsafePath)
        );
        assert!(archive.read_entry_bytes(&zip, 2, 16).is_ok());
    }

    #[test]
    fn unsupported_method_and_encrypted_flag() {
        let zip = build_zip(&[("a.bin", 99, b"data")]);
        let archive = parse_archive_bytes(&zip).unwrap();
        assert_eq!(
            archive.read_entry_bytes(&zip, 0, 16),
            Err(ArchiveError::UnsupportedMethod(99))
        );
        // 中央目录 flags 置加密位。
        let mut zip2 = build_zip(&[("a.txt", 0, b"data")]);
        let cd = zip2.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        zip2[cd + 8] |= 0x01;
        let archive2 = parse_archive_bytes(&zip2).unwrap();
        assert_eq!(
            archive2.read_entry_bytes(&zip2, 0, 16),
            Err(ArchiveError::Encrypted)
        );
    }

    #[test]
    fn text_entry_and_preview_decoding() {
        assert!(is_text_entry_name("META-INF/MANIFEST.MF"));
        assert!(is_text_entry_name("res/layout/main.xml"));
        assert!(is_text_entry_name("assets/config.json"));
        assert!(!is_text_entry_name("classes.dex"));
        assert!(!is_text_entry_name("lib/arm64-v8a/libx.so"));
        assert_eq!(decode_text_preview(b"a\0b"), None);
        assert_eq!(
            decode_text_preview("中文".as_bytes()).as_deref(),
            Some("中文")
        );
        // 非法 UTF-8 容错为替换字符。
        assert!(decode_text_preview(&[0xFF, b'a']).unwrap().contains('a'));
    }

    #[test]
    fn manifest_mf_continuation_and_main_section() {
        let attrs = parse_manifest_mf(
            "Manifest-Version: 1.0\r\nMain-Class: com.example.VeryLong\r\n ClassName\r\n\r\nName: other\r\nX: y\r\n",
        );
        assert_eq!(
            attrs,
            vec![
                ("Manifest-Version".to_string(), "1.0".to_string()),
                (
                    "Main-Class".to_string(),
                    "com.example.VeryLongClassName".to_string()
                ),
            ]
        );
    }

    #[test]
    fn jar_summary_counts() {
        let zip = build_zip(&[
            (
                "META-INF/MANIFEST.MF",
                8,
                b"Manifest-Version: 1.0\nImplementation-Title: Demo\n",
            ),
            ("META-INF/DEMO.SF", 0, b"sig"),
            ("META-INF/DEMO.RSA", 0, b"sig"),
            ("com/example/A.class", 0, b"\xca\xfe"),
            ("com/example/B.class", 0, b"\xca\xfe"),
        ]);
        let archive = parse_archive_bytes(&zip).unwrap();
        let mut cursor = std::io::Cursor::new(&zip);
        let summary = archive.jar_summary(&mut cursor, zip.len() as u64);
        assert_eq!(summary.class_count, 2);
        assert_eq!(summary.signature_files.len(), 2);
        assert!(summary
            .manifest_attrs
            .contains(&("Implementation-Title".to_string(), "Demo".to_string())));
    }

    #[test]
    fn aar_summary_counts() {
        let zip = build_zip(&[
            (
                "AndroidManifest.xml",
                8,
                b"<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"com.example.lib\"></manifest>",
            ),
            ("classes.jar", 0, b"PK\x03\x04fake"),
            ("res/layout/main.xml", 0, b"<LinearLayout/>"),
            ("res/values/strings.xml", 0, b"<resources/>"),
            ("jni/arm64-v8a/libdemo.so", 0, b"\x7fELF"),
            ("R.txt", 0, b"int string app_name 0x7f000001\n"),
        ]);
        let archive = parse_archive_bytes(&zip).unwrap();
        let mut cursor = std::io::Cursor::new(&zip);
        let summary = archive.aar_summary(&mut cursor, zip.len() as u64);
        assert_eq!(summary.package.as_deref(), Some("com.example.lib"));
        assert_eq!(summary.classes_jar_size, Some(8));
        assert_eq!(summary.resource_count, 2);
        assert_eq!(summary.native_libs, vec!["jni/arm64-v8a/libdemo.so"]);
        assert!(summary.has_r_txt);
        // 只认 manifest 标签内的 package，不误取其它元素。
        assert_eq!(
            parse_aar_manifest_package("<manifest><activity package=\"x.y\"/></manifest>"),
            None
        );
    }

    /// 构造最小 AXML：UTF-8 字符串池 + manifest/uses-sdk/
    /// uses-permission/activity/service 元素。
    fn build_axml() -> Vec<u8> {
        let strings: Vec<&str> = vec![
            "manifest",
            "package",
            "com.example.demo",
            "versionCode",
            "versionName",
            "1.2.3",
            "uses-sdk",
            "minSdkVersion",
            "targetSdkVersion",
            "uses-permission",
            "name",
            "android.permission.INTERNET",
            "android.permission.CAMERA",
            "activity",
            "service",
            "receiver",
            "provider",
        ];
        let idx = |s: &str| strings.iter().position(|x| *x == s).unwrap() as u32;
        // 字符串池 chunk。
        let mut pool_data = Vec::new();
        let mut offsets = Vec::new();
        for s in &strings {
            offsets.push(pool_data.len() as u32);
            pool_data.push(s.chars().count() as u8);
            pool_data.push(s.len() as u8);
            pool_data.extend_from_slice(s.as_bytes());
            pool_data.push(0);
        }
        while pool_data.len() % 4 != 0 {
            pool_data.push(0);
        }
        let strings_start = 28 + strings.len() * 4;
        let pool_size = strings_start + pool_data.len();
        let mut pool = Vec::new();
        pool.extend_from_slice(&AXML_STRING_POOL.to_le_bytes());
        pool.extend_from_slice(&28u16.to_le_bytes());
        pool.extend_from_slice(&(pool_size as u32).to_le_bytes());
        pool.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // styleCount
        pool.extend_from_slice(&0x100u32.to_le_bytes()); // UTF-8 flag
        pool.extend_from_slice(&(strings_start as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // stylesStart
        for off in &offsets {
            pool.extend_from_slice(&off.to_le_bytes());
        }
        pool.extend_from_slice(&pool_data);

        // 元素 chunk：attrs 为 (名, 值)；值 String 走 rawValue，
        // Int 走 typedValue。
        let element = |name: &str, attrs: &[(&str, AttrValue)]| -> Vec<u8> {
            let mut chunk = Vec::new();
            let size = 36 + attrs.len() * 20;
            chunk.extend_from_slice(&AXML_START_ELEMENT.to_le_bytes());
            chunk.extend_from_slice(&16u16.to_le_bytes()); // headerSize
            chunk.extend_from_slice(&(size as u32).to_le_bytes());
            chunk.extend_from_slice(&0u32.to_le_bytes()); // lineNumber
            chunk.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // comment
            chunk.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // ns
            chunk.extend_from_slice(&idx(name).to_le_bytes());
            chunk.extend_from_slice(&20u16.to_le_bytes()); // attributeStart
            chunk.extend_from_slice(&20u16.to_le_bytes()); // attributeSize
            chunk.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
            chunk.extend_from_slice(&0u16.to_le_bytes()); // idIndex
            chunk.extend_from_slice(&0u16.to_le_bytes()); // classIndex
            chunk.extend_from_slice(&0u16.to_le_bytes()); // styleIndex
            for (attr_name, value) in attrs {
                chunk.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // ns
                chunk.extend_from_slice(&idx(attr_name).to_le_bytes());
                match value {
                    AttrValue::Str(s) => {
                        chunk.extend_from_slice(&idx(s).to_le_bytes()); // rawValue
                        chunk.extend_from_slice(&8u16.to_le_bytes());
                        chunk.push(0);
                        chunk.push(0x03); // TYPE_STRING
                        chunk.extend_from_slice(&idx(s).to_le_bytes());
                    }
                    AttrValue::Int(n) => {
                        chunk.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                        chunk.extend_from_slice(&8u16.to_le_bytes());
                        chunk.push(0);
                        chunk.push(0x10); // TYPE_INT_DEC
                        chunk.extend_from_slice(&(*n as i32 as u32).to_le_bytes());
                    }
                }
            }
            chunk
        };

        let mut body = pool;
        body.extend(element(
            "manifest",
            &[
                ("package", AttrValue::Str("com.example.demo".into())),
                ("versionCode", AttrValue::Int(42)),
                ("versionName", AttrValue::Str("1.2.3".into())),
            ],
        ));
        body.extend(element(
            "uses-sdk",
            &[
                ("minSdkVersion", AttrValue::Int(24)),
                ("targetSdkVersion", AttrValue::Int(34)),
            ],
        ));
        body.extend(element(
            "uses-permission",
            &[("name", AttrValue::Str("android.permission.INTERNET".into()))],
        ));
        body.extend(element(
            "uses-permission",
            &[("name", AttrValue::Str("android.permission.CAMERA".into()))],
        ));
        body.extend(element("activity", &[]));
        body.extend(element("activity", &[]));
        body.extend(element("service", &[]));
        body.extend(element("receiver", &[]));
        body.extend(element("provider", &[]));

        let mut out = Vec::new();
        out.extend_from_slice(&0x0003u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn axml_manifest_summary() {
        let manifest = parse_axml(&build_axml()).expect("axml");
        assert_eq!(manifest.package.as_deref(), Some("com.example.demo"));
        assert_eq!(manifest.version_code, Some(42));
        assert_eq!(manifest.version_name.as_deref(), Some("1.2.3"));
        assert_eq!(manifest.min_sdk, Some(24));
        assert_eq!(manifest.target_sdk, Some(34));
        assert_eq!(manifest.permissions.len(), 2);
        assert_eq!(manifest.activities, 2);
        assert_eq!(manifest.services, 1);
        assert_eq!(manifest.receivers, 1);
        assert_eq!(manifest.providers, 1);
        assert!(parse_axml(b"plain xml text").is_none());
        assert!(parse_axml(&build_axml()[..20]).is_none());
    }

    /// 构造最小 dex：字符串表 + 类型表 + class_defs。
    fn build_dex(classes: &[&str]) -> Vec<u8> {
        let header = 112usize;
        let string_ids_off = header;
        let type_ids_off = string_ids_off + classes.len() * 4;
        let class_defs_off = type_ids_off + classes.len() * 4;
        let strings_off = class_defs_off + classes.len() * 32;
        let mut string_offsets = Vec::new();
        let mut string_data = Vec::new();
        for class in classes {
            string_offsets.push((strings_off + string_data.len()) as u32);
            string_data.push(class.len() as u8); // uleb128 长度（<128）
            string_data.extend_from_slice(class.as_bytes());
            string_data.push(0);
        }
        let file_size = strings_off + string_data.len();
        let mut dex = vec![0u8; file_size];
        dex[0..8].copy_from_slice(b"dex\n035\0");
        let put = |dex: &mut [u8], off: usize, value: u32| {
            dex[off..off + 4].copy_from_slice(&value.to_le_bytes());
        };
        put(&mut dex, 32, file_size as u32);
        put(&mut dex, 36, header as u32);
        put(&mut dex, 56, classes.len() as u32);
        put(&mut dex, 60, string_ids_off as u32);
        put(&mut dex, 64, classes.len() as u32);
        put(&mut dex, 68, type_ids_off as u32);
        put(&mut dex, 96, classes.len() as u32);
        put(&mut dex, 100, class_defs_off as u32);
        for (i, off) in string_offsets.iter().enumerate() {
            put(&mut dex, string_ids_off + i * 4, *off);
            put(&mut dex, type_ids_off + i * 4, i as u32);
            put(&mut dex, class_defs_off + i * 32, i as u32);
        }
        dex[strings_off..].copy_from_slice(&string_data);
        dex
    }

    #[test]
    fn dex_class_list() {
        let dex = build_dex(&["Lcom/example/Main;", "Lcom/example/Util;"]);
        let (count, classes) = parse_dex_classes(&dex).expect("dex");
        assert_eq!(count, 2);
        assert_eq!(classes, vec!["Lcom/example/Main;", "Lcom/example/Util;"]);
        assert!(parse_dex_classes(b"not dex").is_none());
        assert!(parse_dex_classes(&dex[..60]).is_none());
    }

    #[test]
    fn apk_summary_end_to_end() {
        let axml = build_axml();
        let dex = build_dex(&["Lcom/example/Main;"]);
        let zip = build_zip(&[
            ("AndroidManifest.xml", 8, &axml),
            ("classes.dex", 8, &dex),
            ("classes2.dex", 0, &dex),
            ("lib/arm64-v8a/libdemo.so", 0, b"\x7fELF"),
            ("res/layout/main.xml", 8, b"<LinearLayout/>"),
        ]);
        let archive = parse_archive_bytes(&zip).unwrap();
        let mut cursor = std::io::Cursor::new(&zip);
        let summary = archive.apk_summary(&mut cursor, zip.len() as u64);
        let manifest = summary.manifest.expect("manifest");
        assert_eq!(manifest.package.as_deref(), Some("com.example.demo"));
        assert_eq!(summary.dexes.len(), 2);
        assert_eq!(summary.dexes[0].class_count, 1);
        assert_eq!(summary.native_libs, vec!["lib/arm64-v8a/libdemo.so"]);
    }
}
