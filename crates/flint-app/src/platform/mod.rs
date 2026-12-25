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

/// 外部进程调用描述（参数数组形式，绝不经过 shell 字符串拼接，防止注入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ExternalCommand {
    fn to_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd
    }

    fn run_status(&self) -> bool {
        self.to_command()
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn spawn_detached(&self) -> bool {
        match self.to_command().spawn() {
            Ok(mut child) => {
                // 后台 wait 回收子进程，避免 xdg-open/open 退出后留僵尸；
                // 不阻塞 UI 线程等默认应用本身退出。
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(_) => false,
        }
    }
}

/// 将本地路径编码为 RFC 8089 `file://` URI（保留 `/`，编码非 unreserved 字节与 UTF-8）。
///
/// 特别对 `,`（`%2C`）和 `'`（`%27`）做编码，确保传给 `dbus-send` 的
/// `array:string:<uri>` 不会被逗号拆分成多个参数，也不含任何 shell 元字符。
pub fn file_uri_for_path(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    let mut uri = String::with_capacity(raw.len() + 16);
    uri.push_str("file://");
    if !raw.starts_with('/') {
        uri.push('/');
    }
    for byte in raw.as_bytes() {
        let keep = matches!(
            *byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/'
        );
        if keep {
            uri.push(*byte as char);
        } else {
            uri.push('%');
            let hex = b"0123456789ABCDEF";
            uri.push(hex[(*byte >> 4) as usize] as char);
            uri.push(hex[(*byte & 0x0F) as usize] as char);
        }
    }
    uri
}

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

/// Linux 优先通过 `org.freedesktop.FileManager1.ShowItems` D-Bus 方法选中文件。
///
/// 不引入 `Cargo.lock` 之外的新 crate，直接使用系统 `dbus-send` 参数数组调用。
pub fn linux_file_manager1_command(full_path: &std::path::Path) -> ExternalCommand {
    ExternalCommand {
        program: "dbus-send".to_string(),
        args: vec![
            "--session".to_string(),
            "--print-reply".to_string(),
            "--reply-timeout=3000".to_string(),
            "--dest=org.freedesktop.FileManager1".to_string(),
            "/org/freedesktop/FileManager1".to_string(),
            "org.freedesktop.FileManager1.ShowItems".to_string(),
            format!("array:string:{}", file_uri_for_path(full_path)),
            "string:".to_string(),
        ],
    }
}

/// 按平台构造「在文件管理器中显示」命令（Linux 处返回 `xdg-open` 回退命令）。
pub fn reveal_command_for_os(
    os: &str,
    full_path: &std::path::Path,
    is_dir: bool,
) -> ExternalCommand {
    match os {
        "macos" => ExternalCommand {
            program: "open".to_string(),
            args: vec!["-R".to_string(), full_path.to_string_lossy().into_owned()],
        },
        "windows" => ExternalCommand {
            program: "explorer".to_string(),
            args: vec![format!("/select,{}", full_path.display())],
        },
        _ => ExternalCommand {
            program: "xdg-open".to_string(),
            args: vec![linux_reveal_target(full_path, is_dir)
                .to_string_lossy()
                .into_owned()],
        },
    }
}

/// 按平台构造「用默认应用打开文件」命令。
pub fn open_path_command_for_os(os: &str, full_path: &std::path::Path) -> ExternalCommand {
    match os {
        "macos" => ExternalCommand {
            program: "open".to_string(),
            args: vec![full_path.to_string_lossy().into_owned()],
        },
        "windows" => ExternalCommand {
            program: "rundll32".to_string(),
            args: vec![
                "url.dll,FileProtocolHandler".to_string(),
                full_path.to_string_lossy().into_owned(),
            ],
        },
        _ => ExternalCommand {
            program: "xdg-open".to_string(),
            args: vec![full_path.to_string_lossy().into_owned()],
        },
    }
}

/// 打开 Finder / 资源管理器定位到文件。
///
/// macOS 用 `open -R` 在 Finder 里选中该文件；Linux 优先经
/// `org.freedesktop.FileManager1.ShowItems` 选中，失败回退 `xdg-open`
/// 打开所在目录。失败返回 `false` 不 panic——这是便利功能，
/// 打不开不应该让应用崩溃。
pub fn reveal_in_file_manager(full_path: &std::path::Path) -> bool {
    let is_dir = full_path.is_dir();
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        return reveal_command_for_os(std::env::consts::OS, full_path, is_dir).run_status();
    }
    if !is_dir && linux_file_manager1_command(full_path).run_status() {
        return true;
    }
    reveal_command_for_os(std::env::consts::OS, full_path, is_dir).run_status()
}

/// 用系统默认应用打开本地文件（不等待子进程退出，避免阻塞 UI 线程）。
///
/// 失败返回 `false` 由调用方经 Toast 提示，不 panic。
pub fn open_with_default_app(full_path: &std::path::Path) -> bool {
    open_path_command_for_os(std::env::consts::OS, full_path).spawn_detached()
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
    fn reveal_command_builds_platform_args_without_shell() {
        use std::path::Path;
        let path = Path::new("/tmp/经传/demo;rm -rf.heic");

        let mac = reveal_command_for_os("macos", path, false);
        assert_eq!(mac.program, "open");
        assert_eq!(mac.args, vec!["-R", "/tmp/经传/demo;rm -rf.heic"]);

        let win = reveal_command_for_os("windows", path, false);
        assert_eq!(win.program, "explorer");
        assert_eq!(win.args, vec!["/select,/tmp/经传/demo;rm -rf.heic"]);

        let linux_fallback = reveal_command_for_os("linux", path, false);
        assert_eq!(linux_fallback.program, "xdg-open");
        assert_eq!(linux_fallback.args, vec!["/tmp/经传"]);

        let linux_dir = reveal_command_for_os("linux", Path::new("/tmp/经传"), true);
        assert_eq!(linux_dir.program, "xdg-open");
        assert_eq!(linux_dir.args, vec!["/tmp/经传"]);
    }

    #[test]
    fn linux_file_manager1_command_encodes_file_uri_safely() {
        use std::path::Path;
        let path = Path::new("/tmp/经传 文件,1'2.heic");
        let cmd = linux_file_manager1_command(path);
        assert_eq!(cmd.program, "dbus-send");
        assert_eq!(cmd.args[0], "--session");
        assert_eq!(cmd.args[2], "--reply-timeout=3000");
        assert_eq!(cmd.args[3], "--dest=org.freedesktop.FileManager1");
        assert_eq!(cmd.args[4], "/org/freedesktop/FileManager1");
        assert_eq!(cmd.args[5], "org.freedesktop.FileManager1.ShowItems");
        assert_eq!(
            cmd.args[6],
            "array:string:file:///tmp/%E7%BB%8F%E4%BC%A0%20%E6%96%87%E4%BB%B6%2C1%272.heic"
        );
        assert_eq!(cmd.args[7], "string:");
    }

    #[test]
    fn open_path_command_builds_platform_args() {
        use std::path::Path;
        let path = Path::new("/tmp/photo.heic");

        let mac = open_path_command_for_os("macos", path);
        assert_eq!(mac.program, "open");
        assert_eq!(mac.args, vec!["/tmp/photo.heic"]);

        let linux = open_path_command_for_os("linux", path);
        assert_eq!(linux.program, "xdg-open");
        assert_eq!(linux.args, vec!["/tmp/photo.heic"]);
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
