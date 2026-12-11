//! 文本层：编码探测、换行符归一与大文件保护。

pub mod encoding;

pub use encoding::{detect_encoding, DecodedText, EncodingChoice, LineEnding, LargeFileGuard};
