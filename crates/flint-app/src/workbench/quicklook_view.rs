// Donglu Huang (donglua)
//! macOS QuickLook 预览：把系统 `QLPreviewView` 经 GPUI `NativeView`
//! 嵌入二进制 Tab，接管内置预览处理不了的格式（PDF、音视频、
//! Office 文档、字体、磁盘镜像等二进制文件）。
//!
//! 非 macOS 平台不创建任何原生视图，`tab_element` 恒返回 `None`，
//! 调用方回落到统一「无法预览」兜底页 + 十六进制预览，行为不变。
//!
//! macOS 11–13 同样不创建：GPUI 平台层 attach 原生视图时无条件
//! 发送 macOS 14 才有的 `setClipsToBounds:`，低版本会抛未捕获
//! 异常崩溃；创建前先过版本闸（见 `mac::native_view_supported`），
//! 不达标与非 macOS 一样走兜底页。
//!
//! 生命周期：`NativeView` 句柄随 Tab 状态保存在 `TabHost` 里；
//! Tab 关闭/重命名时状态被移除，句柄 drop 后 GPUI 自动把原生视图
//! 从窗口层级摘除。视图的 frame 与可见性由 GPUI 按元素绘制结果
//! 接管（未绘制即隐藏），本模块不手动管理。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ui_kit::prelude::*;

/// 一个二进制 Tab 的 QuickLook 预览状态（按路径存于 `TabHost`）。
pub struct QuickLookTabState {
    /// 预览文件的绝对路径（仅 macOS 创建原生视图时读；其他平台
    /// 状态根本不会被创建，此字段只存不用）。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    abs_path: PathBuf,
    /// 原生视图附件（仅 macOS）。`None` 表示尚未创建或创建失败。
    #[cfg(target_os = "macos")]
    attachment: Option<MacAttachment>,
    /// 创建已失败：不再每帧重试，调用方走兜底页。
    failed: bool,
}

/// macOS 原生附件：GPUI 句柄 + 保留的 `QLPreviewView` 本体。
#[cfg(target_os = "macos")]
struct MacAttachment {
    /// GPUI 原生视图句柄（drop 即摘除）。
    native_view: NativeView,
    /// 保留视图本体，用于文件变更后 `refreshPreviewItem`。
    preview: objc2::rc::Retained<objc2_quick_look_ui::QLPreviewView>,
}

impl QuickLookTabState {
    pub fn new(abs_path: PathBuf) -> Self {
        Self {
            abs_path,
            #[cfg(target_os = "macos")]
            attachment: None,
            failed: false,
        }
    }

    /// 文件在磁盘上变更后刷新预览（仅 macOS 且视图已创建时生效）。
    pub fn refresh(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(attachment) = &self.attachment {
            // SAFETY: preview 是存活的 QLPreviewView，刷新是其公开 API；
            // 状态只在主线程（UI 线程）访问。
            unsafe { attachment.preview.refreshPreviewItem() };
        }
    }

    /// 视图是否已创建失败（供调用方与测试确认回落状态）。
    pub fn creation_failed(&self) -> bool {
        self.failed
    }
}

/// 取（或懒创建）某二进制 Tab 的 QuickLook 元素。
///
/// 仅 macOS 且创建成功时返回 `Some`；非 macOS、创建失败均返回
/// `None`，调用方据此渲染原有兜底页。创建失败会记在状态里，
/// 后续帧不再重试。
pub fn tab_element(
    views: &mut HashMap<String, QuickLookTabState>,
    path: &str,
    abs_path: &Path,
    background: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (views, path, abs_path, background, window, cx);
        None
    }
    #[cfg(target_os = "macos")]
    {
        // 版本闸：低于 macOS 14 时 GPUI 的 attach 必崩（见模块文档），
        // 连状态都不建，渲染与刷新路径自然全部落到兜底页。
        if !mac::native_view_supported() {
            return None;
        }
        let state = views
            .entry(path.to_string())
            .or_insert_with(|| QuickLookTabState::new(abs_path.to_path_buf()));
        if state.failed {
            return None;
        }
        if state.attachment.is_none() {
            match mac::attach(&state.abs_path, window, cx) {
                Some(attachment) => state.attachment = Some(attachment),
                None => {
                    state.failed = true;
                    return None;
                }
            }
        }
        let attachment = state.attachment.as_ref()?;
        // 背景色与编辑器底色一致，遮住原生视图跟随元素移动/缩放时
        // 一两帧的合成滞后（同色时 set_background 内部直接返回）。
        attachment.native_view.set_background(background, cx);
        Some(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(attachment.native_view.clone())
                .into_any_element(),
        )
    }
}

/// macOS 专属的原生视图创建（objc2 类型安全绑定）。
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::NonNull;

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::MainThreadMarker;
    use objc2_foundation::{NSProcessInfo, NSURL};
    use objc2_quick_look_ui::{QLPreviewItem, QLPreviewView};

    use super::MacAttachment;
    use crate::ui_kit::prelude::{App, NativeView, Window};

    /// 本机 macOS 是否 >= 14（`NSView.clipsToBounds` 的可用线）。
    ///
    /// GPUI 0.3 的 macOS 平台层在 attach 原生视图时无条件发送
    /// `setClipsToBounds:`，该属性 macOS 14 才有，11–13 上会以
    /// unrecognized selector 抛未捕获异常。创建 NativeView 前先
    /// 过这道闸，不达标根本不调 attach。系统版本进程内恒定，
    /// 查一次缓存，避免每帧调用。
    pub(super) fn native_view_supported() -> bool {
        static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SUPPORTED.get_or_init(|| {
            NSProcessInfo::processInfo()
                .operatingSystemVersion()
                .majorVersion
                >= 14
        })
    }

    /// 创建 `QLPreviewView`、挂上文件 URL 并交给 GPUI 接管。
    ///
    /// 任一步失败返回 `None`（调用方标记失败并回落兜底页），绝不 panic。
    pub(super) fn attach(path: &Path, window: &mut Window, cx: &mut App) -> Option<MacAttachment> {
        // 渲染回调必在主线程；拿不到标记说明不在主线程，直接放弃。
        let mtm = MainThreadMarker::new()?;
        // SAFETY: 主线程上创建 AppKit 视图。`new` 等价于 init：
        // 零 frame + Normal 样式，frame 随后由 GPUI 接管。
        let preview = unsafe { QLPreviewView::new(mtm) };
        let url = NSURL::from_file_path(path)?;
        let item: Retained<ProtocolObject<dyn QLPreviewItem>> = ProtocolObject::from_retained(url);
        // SAFETY: preview 是刚创建的 QLPreviewView；NSURL 经绑定声明
        // 遵循 QLPreviewItem 协议，可直接作 previewItem。
        unsafe { preview.setPreviewItem(Some(&item)) };
        let ptr = NonNull::new(Retained::as_ptr(&preview) as *mut c_void)?;
        // SAFETY: ptr 指向存活的 QLPreviewView（本模块另持一份
        // Retained，GPUI 附件亦会 retain）；该视图此前不在任何
        // 视图层级中，符合 NativeView::new 的前置条件。
        let native_view = unsafe { NativeView::new(ptr, window, cx) }.ok()?;
        Some(MacAttachment {
            native_view,
            preview,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_state_is_not_failed() {
        let state = QuickLookTabState::new(PathBuf::from("/tmp/example.pdf"));
        assert!(!state.creation_failed());
    }

    #[test]
    fn refresh_on_fresh_state_is_a_no_op() {
        // 视图未创建时刷新不得 panic（外部变更可能先于首帧渲染到达）。
        let mut state = QuickLookTabState::new(PathBuf::from("/tmp/example.pdf"));
        state.refresh();
        assert!(!state.creation_failed());
    }
}
