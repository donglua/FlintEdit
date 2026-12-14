//! 平台差异收敛：修饰键、路径归一化与数据目录。

pub mod menus;

/// 主修饰键的语义名。
///
/// 代码里一律用 [`Modifiers::primary`] 判断，不写死 `Cmd` 或 `Ctrl`。
/// 这样同一份快捷键注册在 macOS 与 Windows/Linux 上都能用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryModifier {
    /// macOS 的 ⌘。
    Meta,
    /// Windows / Linux 的 Ctrl。
    Control,
}

impl PrimaryModifier {
    /// 当前平台的主修饰键。
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Meta
        } else {
            Self::Control
        }
    }

    /// 快捷键提示里显示的前缀符号。
    ///
    /// macOS 习惯用 `⌘`，其它平台用 `Ctrl+`。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Meta => "⌘",
            Self::Control => "Ctrl+",
        }
    }
}

/// 用户可见文案里的主修饰键名称（不含 `+`）。
///
/// **为什么不复用 [`PrimaryModifier::label`]**：`label()` 返回的是画在快捷键
/// 芯片里的符号（`"⌘"` / `"Ctrl+"`），而界面文案一直是 `"Cmd+Z"` 这种拼法。
/// macOS 既有文案逐字为 `"Cmd+Z"`，若改用 `label()` 会变成 `"⌘+Z"`——
/// 那是文案回归，不是平台化。因此这里独立给出 `"Cmd"` / `"Ctrl"`，
/// 保证 macOS 输出与改动前逐字一致。
///
/// 用法：`format!("{}+Z 可撤销", platform::shortcut_hint_name())`。
pub const fn shortcut_hint_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

/// 撤销回滚（`UndoDiscard`）在文案与状态栏里的快捷键提示。
///
/// 实际键位绑定在 `main.rs` 中避开了文本撤销的 `Cmd/Ctrl+Z`，使用 `Alt+Z`。
pub const fn undo_discard_shortcut_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd+Alt+Z"
    } else {
        "Ctrl+Alt+Z"
    }
}

/// Tooltip / 菜单标注用的完整快捷键文案：主修饰键 + 可选
/// Shift / Alt + 键名。macOS 用符号连写（`⌘⇧F`），其它平台用
/// `Ctrl+Shift+F` 拼法，与 `main.rs::bind_keys` 的实际绑定对应；
/// 调用方只给修饰键组合与键名，不自己拼平台字符串。
pub fn shortcut_label(shift: bool, alt: bool, key: &str) -> String {
    match PrimaryModifier::current() {
        PrimaryModifier::Meta => {
            let mut out = String::from("⌘");
            if alt {
                out.push('⌥');
            }
            if shift {
                out.push('⇧');
            }
            out.push_str(key);
            out
        }
        PrimaryModifier::Control => {
            let mut out = String::from("Ctrl+");
            if alt {
                out.push_str("Alt+");
            }
            if shift {
                out.push_str("Shift+");
            }
            out.push_str(key);
            out
        }
    }
}

/// 当前平台的等宽字体候选表，按优先级排列。
///
/// 每一档都是该平台**默认安装**的等宽族：macOS 的 SF Mono / Menlo、Windows 的
/// Consolas 都是系统自带；Linux 没有事实标准，因此给四个候选覆盖
/// Debian/Ubuntu、Fedora/Arch 与 CJK 混排场景。
///
/// 真实选择由 [`crate::ui_kit::theme::pick_mono_font`] 按「首个已安装」完成，
/// 这里只负责给出候选顺序，不做任何探测——保持纯函数，便于单测。
pub const fn mono_font_families() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["SF Mono", "Menlo", "Monaco", "Courier New"]
    }
    #[cfg(target_os = "windows")]
    {
        &["Consolas", "Cascadia Mono", "Courier New"]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        &[
            "DejaVu Sans Mono",
            "Noto Sans Mono",
            "Liberation Mono",
            "Ubuntu Mono",
        ]
    }
}

/// 把路径归一化成「相对路径 + `/` 分隔」的仓库内表示。
///
/// 三件必须处理的事：
/// 1. Windows 的反斜杠统一成正斜杠，否则变更列表与 Diff 的键对不上。
/// 2. 去掉 `./` 前缀与重复分隔符。
/// 3. 越界的 `..` 直接返回 `None`，不静默夹取——静默夹取会让一个越界路径
///    变成合法路径，进而读写到错误的文件。
pub fn normalize_repo_path(input: &str) -> Option<String> {
    let unified = input.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                // 上跳一层；已经在顶层则越界。
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// 从仓库相对路径取显示用的文件名。
pub fn file_name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 从仓库相对路径取所在目录（不含文件名），根目录返回空串。
pub fn dir_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

/// 路径是否指向 `.git` 内部。
///
/// 变更列表、文件树都不应展示 `.git` 里的内容，
/// 但 `git status` 不会返回它们，此处是给文件树遍历用的兜底。
pub fn is_git_internal(path: &str) -> bool {
    path == ".git" || path.starts_with(".git/")
}

/// 打开 Finder / 资源管理器定位到文件。
///
/// macOS 用 `open -R`（在 Finder 里选中该文件），
/// 其它平台退化为打开所在目录。失败时不 panic——这是便利功能，
/// 打不开不应该让应用崩溃。
/// Linux `xdg-open` 的目标：文件打开所在目录，目录打开它自己。
///
/// 无条件取 `parent()` 的话，对目录点「在文件管理器中显示」
/// 会打开它的上一级，用户还得再双击一次——等于没定位。
/// 抽成纯函数是为了能单测（真调 `xdg-open` 会在测试机上弹窗口）。
fn linux_reveal_target(full_path: &std::path::Path, is_dir: bool) -> &std::path::Path {
    if is_dir {
        full_path
    } else {
        full_path.parent().unwrap_or(full_path)
    }
}

pub fn reveal_in_file_manager(full_path: &std::path::Path) -> bool {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg("-R").arg(full_path);
        c
    } else if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("explorer");
        c.arg(format!("/select,{}", full_path.display()));
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(linux_reveal_target(full_path, full_path.is_dir()));
        c
    };

    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 用系统默认程序打开外部链接（http/https/mailto）。
///
/// 调用方负责 scheme 白名单校验；这里只 spawn 不等待退出，
/// 浏览器进程可能长期存活，等待会卡住 UI 线程。失败返回
/// `false` 由调用方提示，不 panic。
pub fn open_external_url(url: &str) -> bool {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler").arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_modifier_matches_platform() {
        let m = PrimaryModifier::current();
        if cfg!(target_os = "macos") {
            assert_eq!(m, PrimaryModifier::Meta);
            assert_eq!(m.label(), "⌘");
        } else {
            assert_eq!(m, PrimaryModifier::Control);
            assert_eq!(m.label(), "Ctrl+");
        }
    }

    #[test]
    fn linux_reveal_opens_dir_itself_and_file_parent() {
        use std::path::Path;
        assert_eq!(
            linux_reveal_target(Path::new("/repo/src"), true),
            Path::new("/repo/src")
        );
        assert_eq!(
            linux_reveal_target(Path::new("/repo/src/main.rs"), false),
            Path::new("/repo/src")
        );
        assert_eq!(
            linux_reveal_target(Path::new("/repo"), true),
            Path::new("/repo")
        );
    }

    #[test]
    fn normalizes_separators_and_dot_segments() {
        assert_eq!(
            normalize_repo_path("src/main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            normalize_repo_path("./src/main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            normalize_repo_path("src//main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            normalize_repo_path("src\\git\\diff.rs").as_deref(),
            Some("src/git/diff.rs"),
            "Windows 反斜杠必须归一化"
        );
        assert_eq!(
            normalize_repo_path("a/./b/../c.rs").as_deref(),
            Some("a/c.rs")
        );
    }

    #[test]
    fn rejects_paths_escaping_root() {
        assert_eq!(normalize_repo_path("../etc/passwd"), None);
        assert_eq!(normalize_repo_path("a/../../x"), None);
        assert_eq!(normalize_repo_path(""), None);
        assert_eq!(normalize_repo_path("."), None);
    }

    #[test]
    fn shortcut_label_matches_platform() {
        if cfg!(target_os = "macos") {
            assert_eq!(shortcut_label(false, false, "K"), "⌘K");
            assert_eq!(shortcut_label(true, true, "F"), "⌘⌥⇧F");
        } else {
            assert_eq!(shortcut_label(false, false, "K"), "Ctrl+K");
            assert_eq!(shortcut_label(true, true, "F"), "Ctrl+Alt+Shift+F");
        }
    }

    #[test]
    fn extracts_file_name_and_dir() {
        assert_eq!(file_name_of("src/git/diff.rs"), "diff.rs");
        assert_eq!(file_name_of("README.md"), "README.md");
        assert_eq!(dir_of("src/git/diff.rs"), "src/git");
        assert_eq!(dir_of("README.md"), "");
    }

    #[test]
    fn handles_non_ascii_paths() {
        assert_eq!(
            normalize_repo_path("docs/中文 文档/说明.md").as_deref(),
            Some("docs/中文 文档/说明.md")
        );
        assert_eq!(file_name_of("docs/中文 文档/说明.md"), "说明.md");
    }

    #[test]
    fn detects_git_internal_paths() {
        assert!(is_git_internal(".git"));
        assert!(is_git_internal(".git/HEAD"));
        assert!(is_git_internal(".git/objects/ab/cdef"));
        assert!(!is_git_internal("src/.gitignore"));
        assert!(!is_git_internal("git/mod.rs"));
    }

    #[test]
    fn shortcut_hint_name_matches_platform() {
        // macOS 文案历来是 "Cmd+Z"，其它平台应为 "Ctrl+Z"。
        // 这条断言守住「平台化不能顺带改掉 macOS 的字面文案」。
        let expected = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        assert_eq!(shortcut_hint_name(), expected);

        // 与 `PrimaryModifier::label()` 刻意不同：后者是快捷键芯片里的符号。
        // 若哪天有人把两者合并，macOS 文案会变成 "⌘+Z"，这里会先红。
        if cfg!(target_os = "macos") {
            assert_ne!(shortcut_hint_name(), PrimaryModifier::current().label());
        }
    }

    #[test]
    fn mono_font_families_are_non_empty_and_platform_appropriate() {
        let families = mono_font_families();
        assert!(!families.is_empty(), "候选表为空会让探测无条件回退系统字体");

        if cfg!(target_os = "macos") {
            assert_eq!(
                families[0], "SF Mono",
                "macOS 首选 SF Mono，缺失时回落 Menlo"
            );
        } else if cfg!(target_os = "windows") {
            assert_eq!(families[0], "Consolas");
        } else {
            assert_eq!(
                families[0], "DejaVu Sans Mono",
                "Linux 上 DejaVu 安装率最高，应作首选"
            );
            assert!(
                !families.contains(&"Menlo"),
                "Linux 无 Menlo，候选表里出现它只会在探测时白跑一次"
            );
        }
    }
}
