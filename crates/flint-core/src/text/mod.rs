//! 文本层：编码探测、换行符归一与大文件保护。

pub mod encoding;
pub mod large_file;

pub use encoding::{detect_encoding, DecodedText, EncodingChoice, LargeFileGuard, LineEnding};
pub use large_file::{
    build_index, is_huge_file, probe_encoding, read_lines, LargeTextIndex, HUGE_FILE_BYTES,
};
