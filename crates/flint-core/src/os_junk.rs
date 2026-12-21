//! 操作系统自动生成的垃圾文件判定。
//!
//! `.DS_Store`（Finder 目录元数据）、`Thumbs.db`（Explorer 缩略图缓存）
//! 这类文件由操作系统在浏览目录时自动写入，与项目内容无关。它们若进入
//! 文件树 / Quick Open / 全局搜索 / 未跟踪变更列表，只会污染视野、
//! 还可能被误暂存提交，因此各入口共用本模块同一份判定、默认不展示。
//!
//! 判定只认**确切名称**（大小写不敏感：macOS / Windows 默认文件系统
//! 不区分大小写，`thumbs.db` 与 `Thumbs.db` 是同一个垃圾文件），
//! 不按「点开头」一刀切——`.gitignore`、`.github`、`.cargo`、`.env`
//! 等正常点文件必须照常显示。

/// 确切名称即系统垃圾的条目（文件或目录，大小写不敏感比对）。
const OS_JUNK_NAMES: &[&str] = &[
    // macOS / Finder
    ".ds_store",
    ".appledouble",
    ".lsoverride",
    ".spotlight-v100",
    ".trashes",
    ".fseventsd",
    ".temporaryitems",
    ".apdisk",
    ".volumeicon.icns",
    ".com.apple.timemachine.donotpresent",
    ".documentrevisions-v100",
    ".pkinstallsandboxmanager",
    ".pkinstallsandboxmanager-systemsoftware",
    "__macosx",
    // Windows / Explorer
    "thumbs.db",
    "ehthumbs.db",
    "ehthumbs_vista.db",
    "desktop.ini",
    "$recycle.bin",
    "system volume information",
    "dumpstack.log.tmp",
    // Linux 桌面环境
    ".directory",
];

/// 单个路径段（文件名或目录名）是否为操作系统垃圾。
pub fn is_os_junk_name(name: &str) -> bool {
    // AppleDouble 资源叉文件：`._<原名>`，解压 / 拷贝到非 HFS 卷时产生。
    // 只认前缀且后面还有原名，`._` 本身不算。
    if name.len() > 2 && name.starts_with("._") {
        return true;
    }
    // Linux 回收站目录 `.Trash-<uid>`。
    if name
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(".trash-"))
    {
        return true;
    }
    OS_JUNK_NAMES
        .iter()
        .any(|junk| name.eq_ignore_ascii_case(junk))
}

/// 仓库相对路径是否落在系统垃圾上（任一段命中即算，
/// 如 `$RECYCLE.BIN/S-1-5-21/...`、`.Trashes/501/...`）。
pub fn is_os_junk_path(rel_path: &str) -> bool {
    rel_path
        .split(['/', '\\'])
        .any(|segment| !segment.is_empty() && is_os_junk_name(segment))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_and_windows_junk_names_match() {
        for name in [
            ".DS_Store",
            "._main.rs",
            ".Spotlight-V100",
            ".Trashes",
            ".fseventsd",
            "__MACOSX",
            "Thumbs.db",
            "thumbs.db",
            "ehthumbs.db",
            "desktop.ini",
            "DESKTOP.INI",
            "$RECYCLE.BIN",
            "System Volume Information",
            ".Trash-1000",
        ] {
            assert!(is_os_junk_name(name), "{name} 应判为系统垃圾");
        }
    }

    #[test]
    fn normal_dotfiles_are_not_junk() {
        for name in [
            ".gitignore",
            ".github",
            ".cargo",
            ".env",
            ".git",
            "main.rs",
            "my.DS_Store",
            "._",
            "a._b",
            "trash",
            "desktop.ini.bak",
        ] {
            assert!(!is_os_junk_name(name), "{name} 不应判为系统垃圾");
        }
    }

    #[test]
    fn junk_path_matches_any_segment() {
        assert!(is_os_junk_path("src/.DS_Store"));
        assert!(is_os_junk_path("$RECYCLE.BIN/S-1-5-21/file.txt"));
        assert!(is_os_junk_path(".Trashes/501/old.rs"));
        assert!(!is_os_junk_path("src/main.rs"));
        assert!(!is_os_junk_path(".github/workflows/ci.yml"));
    }
}
