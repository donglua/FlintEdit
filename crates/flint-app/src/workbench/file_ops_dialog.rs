//! 文件操作弹窗：新建文件 / 新建文件夹 / 重命名 / 删除确认。
//!
//! 入口是文件树右键菜单（`FileTreeEvent::RequestCreate` /
//! `RequestRename`），弹窗本身挂在 Workbench 顶层 overlay——
//! 与分支 / 标签弹窗同一套 `overlay_card` + `OverlayFocus` 原语，
//! 不新造输入组件。左栏只有 240px，弹窗画在面板内会被裁掉。
//!
//! 落盘在弹窗内同步完成（单文件创建 / 改名是微秒级操作），
//! 成功后发事件让 Workbench 做后续：打开新文件、Tab 路径跟随、
//! 文件树重扫、Git 状态刷新。失败（重名 / 非法名 / IO 错误）
//! 留在弹窗内显示错误，不关窗、不崩溃，用户改完名字可直接重试。

use std::path::{Path, PathBuf};

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;
use crate::workbench::file_tree::{base_name, join_rel, parent_rel, validate_entry_name};

/// 文件操作弹窗发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOpsEvent {
    /// 已创建（文件或文件夹），`path` 为仓库相对路径。
    Created {
        path: String,
        is_dir: bool,
    },
    /// 已重命名。已打开的 Tab 需按 `from` → `to` 前缀跟随。
    Renamed {
        from: String,
        to: String,
        is_dir: bool,
    },
    /// 已删除。已打开的 Tab 必须关闭，否则保存会把文件写回来。
    Deleted {
        path: String,
        is_dir: bool,
    },
    Dismiss,
}

impl EventEmitter<FileOpsEvent> for FileOpsDialog {}

/// 弹窗当前的操作模式。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Create {
        parent: String,
        is_dir: bool,
    },
    Rename {
        path: String,
        is_dir: bool,
    },
    Delete {
        path: String,
        is_dir: bool,
        /// 文件夹内文件总数（打开确认时统计，文案写清递归范围）。
        file_count: usize,
        /// 该路径下已打开且有未保存改动的 Tab 数（Workbench 传入）。
        dirty_open: usize,
    },
}

impl Mode {
    fn title(&self) -> &'static str {
        match self {
            Mode::Create { is_dir: false, .. } => tr("New File", "新建文件"),
            Mode::Create { is_dir: true, .. } => tr("New Folder", "新建文件夹"),
            Mode::Rename { .. } => tr("Rename", "重命名"),
            Mode::Delete { is_dir: false, .. } => tr("Delete File", "删除文件"),
            Mode::Delete { is_dir: true, .. } => tr("Delete Folder", "删除文件夹"),
        }
    }

    fn is_delete(&self) -> bool {
        matches!(self, Mode::Delete { .. })
    }

    /// 标题下的上下文行：让用户确认操作落在哪。
    fn context(&self) -> String {
        match self {
            Mode::Create { parent, .. } if parent.is_empty() => {
                tr("Location: repository root", "位置：仓库根目录").to_string()
            }
            Mode::Create { parent, .. } => {
                if crate::i18n::is_zh() {
                    format!("位置：{parent}/")
                } else {
                    format!("Location: {parent}/")
                }
            }
            Mode::Rename { path, .. } => path.clone(),
            Mode::Delete {
                path,
                is_dir,
                file_count,
                dirty_open,
            } => {
                let mut text = if crate::i18n::is_zh() {
                    if *is_dir {
                        format!(
                            "将递归删除文件夹 {path} 及其全部内容（{file_count} 个文件），此操作不可撤销。"
                        )
                    } else {
                        format!("将删除文件 {path}，此操作不可撤销。")
                    }
                } else if *is_dir {
                    format!(
                        "Folder {path} and all its contents ({file_count} files) will be deleted recursively. This cannot be undone."
                    )
                } else {
                    format!("File {path} will be deleted. This cannot be undone.")
                };
                if *dirty_open > 0 {
                    if crate::i18n::is_zh() {
                        text.push_str(&format!(
                            "警告：有 {dirty_open} 个已打开文件含未保存改动，删除后将一并丢失。"
                        ));
                    } else {
                        text.push_str(&format!(
                            " Warning: {dirty_open} open file(s) have unsaved changes that will be lost."
                        ));
                    }
                }
                text
            }
        }
    }
}

/// 递归统计目录内文件数（确认文案用）。符号链接按文件计、不跟随，
/// 避免链接环把统计挂死；读不到的目录跳过（删除时自然会报错）。
pub fn count_files_recursive(dir: &std::path::Path) -> usize {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(entry.path()),
                Ok(_) => total += 1,
                Err(_) => {}
            }
        }
    }
    total
}

/// 文件操作弹窗状态。
pub struct FileOpsDialog {
    pub open: bool,
    mode: Option<Mode>,
    root: Option<PathBuf>,
    /// 输入框当前文本（`InputEvent::Change` 同步进来，
    /// 确认时不必再读实体，纯逻辑可单测）。
    name: String,
    error: Option<String>,
    input: Option<Entity<InputState>>,
    focus: Option<FocusHandle>,
    /// 删除模式下 Cancel 按钮的焦点句柄：打开删除确认时主动把焦点
    /// 送到 Cancel（安全默认），句柄必须在渲染前就存在于实体里，
    /// 与回滚确认框的 `rollback_cancel_focus` 同一约定。
    cancel_focus: Option<FocusHandle>,
    overlay_focus: OverlayFocus,
}

impl Default for FileOpsDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl FileOpsDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            mode: None,
            root: None,
            name: String::new(),
            error: None,
            input: None,
            focus: None,
            cancel_focus: None,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Enter a name…", "输入名称…")));
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.name = state.read(cx).value().to_string();
                // 改名后旧错误不再成立，清掉免得误导。
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                // 订阅回调没有 window，焦点恢复由卡片 on_key_down
                // 的回车分支补（与 BranchPopover 同一约定）；
                // confirm 成功后 open=false，二次调用是空操作。
                if let Some(ev) = this.confirm() {
                    cx.emit(ev);
                }
                cx.notify();
            }
            _ => {}
        })
        .detach();

        let mut this = Self::new();
        this.input = Some(input);
        this.focus = Some(cx.focus_handle());
        this.cancel_focus = Some(cx.focus_handle());
        this
    }

    pub fn show_create(
        &mut self,
        root: PathBuf,
        parent: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(
            root,
            Mode::Create { parent, is_dir },
            String::new(),
            window,
            cx,
        );
    }

    pub fn show_rename(
        &mut self,
        root: PathBuf,
        path: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = base_name(&path).to_string();
        self.show(root, Mode::Rename { path, is_dir }, initial, window, cx);
    }

    pub fn show_delete(
        &mut self,
        root: PathBuf,
        path: String,
        is_dir: bool,
        dirty_open: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_count = if is_dir {
            count_files_recursive(&root.join(&path))
        } else {
            1
        };
        self.root = Some(root);
        self.mode = Some(Mode::Delete {
            path,
            is_dir,
            file_count,
            dirty_open,
        });
        self.name.clear();
        self.error = None;
        self.open = true;
        self.overlay_focus.capture_from(window, &*cx);
        // 删除确认没有输入框：焦点给 Cancel 按钮（安全默认），
        // 回车只会合成 Cancel 的键盘点击；句柄缺失（单测构造）时
        // 回落到卡片焦点，Esc 才有落点。
        if let Some(focus) = &self.cancel_focus {
            focus.focus(window, cx);
        } else if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn show(
        &mut self,
        root: PathBuf,
        mode: Mode,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.root = Some(root);
        self.mode = Some(mode);
        self.name = initial.clone();
        self.error = None;
        self.open = true;
        self.overlay_focus.capture_from(window, &*cx);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| {
                state.set_value(initial, window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.mode = None;
        self.error = None;
    }

    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 卡片级回车是否应直接确认当前操作。
    ///
    /// 删除模式必须为 `false`：删除不可撤销，回车默认确认等于把
    /// 「打开确认框后顺手回车」变成直接删文件。gpui-kit 1.2 起其
    /// `AlertDialog` 对 `Primary` 确认按钮同样改成默认聚焦 OK、
    /// 破坏性操作要用 Danger 变体把焦点留在 Cancel——本弹窗是自绘
    /// 的，等价做法就是删除模式不让卡片回车触达 `confirm()`，并在
    /// 打开时把焦点送到 Cancel（见 `show_delete`）。新建 / 重命名
    /// 是表单提交语义，回车确认保留。
    fn enter_should_confirm(&self) -> bool {
        !matches!(self.mode, Some(Mode::Delete { .. }))
    }

    /// 执行当前操作。成功关窗并返回事件；失败留在窗内并写 `error`。
    ///
    /// 重命名为同名是合法的「什么都不做」：关窗、不发事件，
    /// 不能报「已存在」——存在的正是它自己。
    fn confirm(&mut self) -> Option<FileOpsEvent> {
        if !self.open {
            return None;
        }
        let (Some(mode), Some(root)) = (self.mode.clone(), self.root.clone()) else {
            self.hide();
            return None;
        };
        if let Mode::Delete { path, is_dir, .. } = &mode {
            let (path, is_dir) = (path.clone(), *is_dir);
            let abs = root.join(&path);
            let result = if is_dir {
                std::fs::remove_dir_all(&abs)
            } else {
                std::fs::remove_file(&abs)
            };
            return match result {
                Ok(()) => {
                    self.hide();
                    Some(FileOpsEvent::Deleted { path, is_dir })
                }
                Err(e) => {
                    self.error = Some(if crate::i18n::is_zh() {
                        format!("删除失败：{e}")
                    } else {
                        format!("Delete failed: {e}")
                    });
                    None
                }
            };
        }
        let name = match validate_entry_name(&self.name) {
            Ok(name) => name,
            Err(msg) => {
                self.error = Some(msg);
                return None;
            }
        };

        match mode {
            Mode::Create { parent, is_dir } => {
                let rel = join_rel(&parent, &name);
                let abs = root.join(&rel);
                if abs.symlink_metadata().is_ok() {
                    self.error = Some(if crate::i18n::is_zh() {
                        format!("已存在：{rel}")
                    } else {
                        format!("Already exists: {rel}")
                    });
                    return None;
                }
                let result = if is_dir {
                    std::fs::create_dir(&abs)
                } else {
                    // create_new：与上面的存在检查之间若有人抢先建了
                    // 同名文件，这里失败而不是把对方内容截断。
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&abs)
                        .map(|_| ())
                };
                match result {
                    Ok(()) => {
                        self.hide();
                        Some(FileOpsEvent::Created { path: rel, is_dir })
                    }
                    Err(e) => {
                        self.error = Some(if crate::i18n::is_zh() {
                            format!("创建失败：{e}")
                        } else {
                            format!("Create failed: {e}")
                        });
                        None
                    }
                }
            }
            Mode::Delete { .. } => unreachable!("删除已在上方处理"),
            Mode::Rename { path, is_dir } => {
                if name == base_name(&path) {
                    self.hide();
                    return None;
                }
                let rel = join_rel(parent_rel(&path), &name);
                let abs_to = root.join(&rel);
                // 目标已存在且不是源文件本身则拒绝。仅大小写
                // 不同的改名在大小写不敏感文件系统上目标就是
                // 源自己（同一 inode），放行；大小写敏感文件
                // 系统上 A.txt 与 a.txt 是两个文件，字符串折叠
                // 判断会误放行并让 rename 原子覆盖目标丢数据，
                // 因此必须比 inode，不能比名字。
                if rename_target_blocked(&root.join(&path), &abs_to) {
                    self.error = Some(if crate::i18n::is_zh() {
                        format!("已存在：{rel}")
                    } else {
                        format!("Already exists: {rel}")
                    });
                    return None;
                }
                match std::fs::rename(root.join(&path), &abs_to) {
                    Ok(()) => {
                        self.hide();
                        Some(FileOpsEvent::Renamed {
                            from: path,
                            to: rel,
                            is_dir,
                        })
                    }
                    Err(e) => {
                        self.error = Some(if crate::i18n::is_zh() {
                            format!("重命名失败：{e}")
                        } else {
                            format!("Rename failed: {e}")
                        });
                        None
                    }
                }
            }
        }
    }
}

/// 重命名目标是否被占用：目标存在且与源不是同一文件。
fn rename_target_blocked(from: &Path, to: &Path) -> bool {
    if to.symlink_metadata().is_err() {
        return false;
    }
    !same_file(from, to)
}

/// 两条路径是否指向同一文件（同一 inode）。
/// Unix 比 dev+ino；其它平台退化为 canonical 路径比较
/// （大小写不敏感卷上 canonical 形式一致）。
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (a.symlink_metadata(), b.symlink_metadata()) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

impl Render for FileOpsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let Some(mode) = self.mode.clone() else {
            return div().into_any_element();
        };

        let mut children: Vec<AnyElement> = vec![
            shell::dialog_header(
                mode.title(),
                // 删除模式回车不确认（见 enter_should_confirm），
                // 标题提示也不能再写「回车确认」，否则与行为矛盾。
                if mode.is_delete() {
                    tr("Esc to cancel", "Esc 取消")
                } else {
                    tr("Enter to confirm · Esc to cancel", "回车确认 · Esc 取消")
                },
                cx,
            )
            .into_any_element(),
            shell::body_text(mode.context(), cx).into_any_element(),
        ];
        if !mode.is_delete() {
            if let Some(input) = &self.input {
                children.push(Input::new(input).into_any_element());
            }
        }
        if let Some(error) = &self.error {
            children.push(shell::error_text(error.clone(), cx).into_any_element());
        }

        // 确认对话框：440px 宽、20px 内边距、12px 纵向间距，
        // 标题/正文/按钮三层分明（macOS 告警框密度）。
        let mut card =
            overlay_card_with_radius(children, &colors, crate::ui_kit::theme::RADIUS_2XL)
                .id("file-ops-card")
                .w(px(440.))
                .p_5()
                .gap_3();
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card
            .occlude()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                }
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        this.hide_and_restore(window, cx);
                        cx.emit(FileOpsEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" if this.enter_should_confirm() => {
                        // 输入框的 PressEnter 可能先于或后于这里触发；
                        // confirm 幂等（成功后 open=false），两边都调安全。
                        // 失败时弹窗仍开着，绝不能恢复焦点把用户踢出输入框。
                        // 删除模式不进此分支：回车留给已获焦的 Cancel
                        // 按钮（GPUI 合成键盘点击），见 enter_should_confirm。
                        let event = this.confirm();
                        if !this.open {
                            this.overlay_focus.restore_to(window, cx);
                        }
                        if let Some(event) = event {
                            cx.emit(event);
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }));

        // 删除模式下 Cancel 挂实体持有的焦点句柄（打开时已获焦），
        // 其余模式走普通对话框按钮（keyed state 焦点）。
        let cancel = if mode.is_delete() {
            match &self.cancel_focus {
                Some(focus) => shell::dialog_button_with_focus(
                    "file-ops-cancel",
                    tr("Cancel", "取消"),
                    ButtonVariant::Secondary,
                    focus,
                    cx,
                ),
                None => shell::dialog_button(
                    "file-ops-cancel",
                    tr("Cancel", "取消"),
                    ButtonVariant::Secondary,
                    window,
                    cx,
                ),
            }
        } else {
            shell::dialog_button(
                "file-ops-cancel",
                tr("Cancel", "取消"),
                ButtonVariant::Secondary,
                window,
                cx,
            )
        }
        .on_click(cx.listener(|this, _, window, cx| {
            this.hide_and_restore(window, cx);
            cx.emit(FileOpsEvent::Dismiss);
            cx.notify();
        }));
        let confirm = shell::dialog_button(
            "file-ops-confirm",
            if mode.is_delete() {
                tr("Delete", "删除")
            } else {
                tr("OK", "确定")
            },
            if mode.is_delete() {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Primary
            },
            window,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            let event = this.confirm();
            if !this.open {
                this.overlay_focus.restore_to(window, cx);
            }
            if let Some(event) = event {
                cx.emit(event);
            }
            cx.notify();
        }));

        card.child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap_2()
                .pt_1()
                .child(cancel)
                .child(confirm),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    // 窗口级测试的框架类型只在本模块出现：`#[gpui_kit::test]` 是 Kit
    // 给消费方规定的 UI 测试入口（见 gpui-kit 文档），上下文类型经
    // Kit 根命名空间转口，不进 ui_kit::prelude 的生产清单。
    use gpui_kit::{KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};

    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("flint_file_ops_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn dialog(root: &Path, mode: Mode, name: &str) -> FileOpsDialog {
        let mut d = FileOpsDialog::new();
        d.open = true;
        d.root = Some(root.to_path_buf());
        d.mode = Some(mode);
        d.name = name.to_string();
        d
    }

    #[test]
    fn create_file_and_dir() {
        let root = temp_root("create");
        std::fs::create_dir_all(root.join("src")).unwrap();

        let mut d = dialog(
            &root,
            Mode::Create {
                parent: "src".into(),
                is_dir: false,
            },
            "new.rs",
        );
        assert_eq!(
            d.confirm(),
            Some(FileOpsEvent::Created {
                path: "src/new.rs".into(),
                is_dir: false
            })
        );
        assert!(root.join("src/new.rs").is_file());
        assert!(!d.open);

        let mut d = dialog(
            &root,
            Mode::Create {
                parent: String::new(),
                is_dir: true,
            },
            "docs",
        );
        assert_eq!(
            d.confirm(),
            Some(FileOpsEvent::Created {
                path: "docs".into(),
                is_dir: true
            })
        );
        assert!(root.join("docs").is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_duplicate_and_illegal_name_stay_open_with_error() {
        let root = temp_root("dup");
        std::fs::write(root.join("a.txt"), "x").unwrap();

        let mut d = dialog(
            &root,
            Mode::Create {
                parent: String::new(),
                is_dir: false,
            },
            "a.txt",
        );
        assert_eq!(d.confirm(), None);
        assert!(d.open, "重名时弹窗应留在打开态让用户改名");
        assert!(d.error.as_deref().unwrap().contains("Already exists"));
        // 原文件内容不被截断。
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "x");

        let mut d = dialog(
            &root,
            Mode::Create {
                parent: String::new(),
                is_dir: false,
            },
            "../evil.txt",
        );
        assert_eq!(d.confirm(), None);
        assert!(d.open && d.error.is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// gpui-kit 1.2 升级守卫：破坏性确认不得被回车默认确认。
    /// 删除模式下卡片回车不得触达 confirm()；新建 / 重命名保留
    /// 表单式的回车提交。
    #[test]
    fn enter_never_confirms_delete() {
        let root = temp_root("enter");
        std::fs::write(root.join("a.txt"), "x").unwrap();

        let d = dialog(
            &root,
            Mode::Delete {
                path: "a.txt".into(),
                is_dir: false,
                file_count: 1,
                dirty_open: 0,
            },
            "",
        );
        assert!(!d.enter_should_confirm(), "删除模式回车不得确认");

        let d = dialog(
            &root,
            Mode::Create {
                parent: String::new(),
                is_dir: false,
            },
            "b.txt",
        );
        assert!(d.enter_should_confirm(), "新建保留回车提交");

        let d = dialog(
            &root,
            Mode::Rename {
                path: "a.txt".into(),
                is_dir: false,
            },
            "b.txt",
        );
        assert!(d.enter_should_confirm(), "重命名保留回车提交");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_file_and_same_name_noop() {
        let root = temp_root("rename");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/old.rs"), "x").unwrap();

        let mut d = dialog(
            &root,
            Mode::Rename {
                path: "src/old.rs".into(),
                is_dir: false,
            },
            "new.rs",
        );
        assert_eq!(
            d.confirm(),
            Some(FileOpsEvent::Renamed {
                from: "src/old.rs".into(),
                to: "src/new.rs".into(),
                is_dir: false
            })
        );
        assert!(root.join("src/new.rs").is_file());
        assert!(!root.join("src/old.rs").exists());

        // 同名重命名：关窗、无事件、不报错。
        let mut d = dialog(
            &root,
            Mode::Rename {
                path: "src/new.rs".into(),
                is_dir: false,
            },
            "new.rs",
        );
        assert_eq!(d.confirm(), None);
        assert!(!d.open && d.error.is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_file_and_dir_recursive() {
        let root = temp_root("delete");
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(root.join("dir/sub")).unwrap();
        std::fs::write(root.join("dir/x.txt"), "x").unwrap();
        std::fs::write(root.join("dir/sub/y.txt"), "y").unwrap();
        assert_eq!(count_files_recursive(&root.join("dir")), 2);

        let mut d = dialog(
            &root,
            Mode::Delete {
                path: "a.txt".into(),
                is_dir: false,
                file_count: 1,
                dirty_open: 0,
            },
            "",
        );
        assert_eq!(
            d.confirm(),
            Some(FileOpsEvent::Deleted {
                path: "a.txt".into(),
                is_dir: false
            })
        );
        assert!(!root.join("a.txt").exists());

        let mut d = dialog(
            &root,
            Mode::Delete {
                path: "dir".into(),
                is_dir: true,
                file_count: 2,
                dirty_open: 1,
            },
            "",
        );
        // 确认文案必须写清递归范围与未保存改动警告。
        let ctx = d.mode.as_ref().unwrap().context();
        assert!(
            ctx.contains("recursively") && ctx.contains("2 files"),
            "{ctx}"
        );
        assert!(ctx.contains("unsaved changes"), "{ctx}");
        assert_eq!(
            d.confirm(),
            Some(FileOpsEvent::Deleted {
                path: "dir".into(),
                is_dir: true
            })
        );
        assert!(!root.join("dir").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_missing_file_errors_and_stays_open() {
        let root = temp_root("delete_missing");
        let mut d = dialog(
            &root,
            Mode::Delete {
                path: "nope.txt".into(),
                is_dir: false,
                file_count: 1,
                dirty_open: 0,
            },
            "",
        );
        assert_eq!(d.confirm(), None);
        assert!(d.open && d.error.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_onto_existing_is_rejected() {
        let root = temp_root("rename_dup");
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();

        let mut d = dialog(
            &root,
            Mode::Rename {
                path: "a.txt".into(),
                is_dir: false,
            },
            "b.txt",
        );
        assert_eq!(d.confirm(), None);
        assert!(d.open && d.error.is_some());
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b");

        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn case_only_rename_onto_sibling_is_rejected_on_case_sensitive_fs() {
        let root = temp_root("rename_case");
        std::fs::write(root.join("A.txt"), "upper").unwrap();
        // 大小写敏感文件系统上 a.txt 是另一个文件；不敏感
        // 文件系统上写入会落到同一文件，此时跳过本断言。
        std::fs::write(root.join("a.txt"), "lower").unwrap();
        if std::fs::read_to_string(root.join("A.txt")).unwrap() != "upper" {
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let mut d = dialog(
            &root,
            Mode::Rename {
                path: "A.txt".into(),
                is_dir: false,
            },
            "a.txt",
        );
        assert_eq!(d.confirm(), None);
        assert!(d.open && d.error.is_some());
        // 两个文件内容都不得被覆盖。
        assert_eq!(
            std::fs::read_to_string(root.join("A.txt")).unwrap(),
            "upper"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "lower"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn case_only_rename_same_file_is_allowed() {
        let root = temp_root("rename_case_same");
        std::fs::write(root.join("Main.rs"), "x").unwrap();
        // 目标不存在（敏感 FS）或就是源自己（不敏感 FS），
        // 两种情形都应放行。
        assert!(!rename_target_blocked(
            &root.join("Main.rs"),
            &root.join("main.rs")
        ));
        assert!(!rename_target_blocked(
            &root.join("Main.rs"),
            &root.join("Main.rs")
        ));
        let mut d = dialog(
            &root,
            Mode::Rename {
                path: "Main.rs".into(),
                is_dir: false,
            },
            "main.rs",
        );
        assert!(matches!(d.confirm(), Some(FileOpsEvent::Renamed { .. })));
        assert!(root.join("main.rs").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 窗口级测试的公共搭建：真窗口里只挂 FileOpsDialog 本体，
    /// 初始化走与生产入口同一套 `ui_kit::init`，打开删除确认
    /// （目标文件 `a.txt` 须已存在于 `root` 下）并完成首帧绘制——
    /// Tab 顺序表在绘制期才建好，焦点断言必须在绘制后做。
    fn open_delete_dialog<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
    ) -> (Entity<FileOpsDialog>, &'a mut VisualTestContext) {
        cx.update(crate::ui_kit::init);
        let (dialog, cx) = cx.add_window_view(|window, cx| FileOpsDialog::with_window(window, cx));
        dialog.update_in(cx, |this, window, cx| {
            this.show_delete(
                root.to_path_buf(),
                "a.txt".to_string(),
                false,
                0,
                window,
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (dialog, cx)
    }

    /// 删除框打开后 Tab 必须能离开 Cancel 到达 Delete：两个按钮
    /// 是框内仅有的 Tab 停靠点，焦点应在其间循环。修复前两个
    /// 句柄都没有 tab_stop，focus_next 原地不动，本测试为红。
    #[gpui_kit::test]
    fn delete_dialog_tab_cycles_between_cancel_and_delete(cx: &mut TestAppContext) {
        let root = temp_root("tab_cycle");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let (dialog, cx) = open_delete_dialog(cx, &root);
        let cancel = cx.update(|_, cx| dialog.read(cx).cancel_focus.clone().unwrap());
        cx.update(|window, cx| {
            assert!(cancel.is_focused(window), "打开删除框后焦点应在 Cancel");
            window.focus_next(cx);
            assert!(
                !cancel.is_focused(window),
                "focus_next 后焦点应到达 Delete（离开 Cancel）"
            );
            window.focus_next(cx);
            assert!(cancel.is_focused(window), "再 Tab 应环回 Cancel");
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 焦点到 Delete 后按 Enter 必须真正走确认路径（文件被删、
    /// 弹窗关闭），而不是只停留在谓词层面的「可以确认」。
    #[gpui_kit::test]
    fn delete_dialog_enter_on_delete_confirms(cx: &mut TestAppContext) {
        let root = temp_root("enter_delete");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let (dialog, cx) = open_delete_dialog(cx, &root);
        cx.update(|window, cx| window.focus_next(cx));
        // 焦点变更后必须再绘制一帧：GPUI 的键盘点击监听在绘制期
        // 按「当时是否获焦」注册给元素，Delete 在上一帧未获焦、
        // 没有监听。真实应用里 Tab 后总会先出一帧，这里补上。
        cx.update(|window, cx| window.draw(cx).clear(cx));
        // 不能用 simulate_keystrokes：gpui 0.3.0 的
        // Window::dispatch_keystroke 只发 KeyDown，而键盘点击要
        // 等 KeyUp 才合成。按下/抬起一对事件显式发全。
        let enter = Keystroke::parse("enter").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: enter.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke: enter });
        assert!(
            !root.join("a.txt").exists(),
            "Delete 获焦后回车应真正删除文件"
        );
        let open = cx.update(|_, cx| dialog.read(cx).open);
        assert!(!open, "确认后弹窗应关闭");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 长按 Enter 打开删除框的场景：按键未释放时的重复 keydown
    /// （is_held）落在已获焦的 Cancel 上，松手不得触发取消关窗。
    /// 修复前没有 is_held 守卫，重复 keydown 会武装 Cancel 的
    /// 键盘点击、KeyUp 即关窗，本测试为红。
    #[gpui_kit::test]
    fn delete_dialog_held_enter_does_not_trigger_cancel(cx: &mut TestAppContext) {
        let root = temp_root("held_enter");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let (dialog, cx) = open_delete_dialog(cx, &root);
        let enter = Keystroke::parse("enter").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: enter.clone(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke: enter });
        let open = cx.update(|_, cx| dialog.read(cx).open);
        assert!(open, "长按回车的重复 keydown 不得触发 Cancel 关窗");
        assert!(root.join("a.txt").exists(), "文件不得被动过");
        let _ = std::fs::remove_dir_all(&root);
    }
}
