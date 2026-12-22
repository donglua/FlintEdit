//! JAR / APK / AAR / ZIP 归档 Tab 视图：摘要卡、条目列表与文本预览。
//!
//! 解析与有界读取在 `flint_core::archive`；本模块只持有视图状态
//! （选中条目、预览文本、滚动位置）并渲染。归档文件本身不常驻
//! 内存：打开时只读中央目录与摘要条目，点击文本条目时按偏移
//! Seek 读取并有界解压（64 KiB 上限）。

use std::path::PathBuf;

use crate::i18n::tr;
use crate::ui_kit::components::card::{card_section_title, group_card};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use flint_core::archive::{
    decode_text_preview, is_text_entry_name, parse_archive, AarSummary, ApkSummary, Archive,
    ArchiveKind, JarSummary, TEXT_PREVIEW_BYTES,
};

use super::image_view::format_byte_size;
use super::tabs::TabHost;

/// 条目列表最多渲染的行数；超出标注截断（中央目录本身
/// 已有条目数上限，渲染上限防大归档卡住首帧）。
pub const MAX_RENDERED_ENTRIES: usize = 1000;

/// 选中条目的预览内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPreview {
    pub name: String,
    /// 文本内容；非文本/不可读时为 `None`，原因在 `note`。
    pub text: Option<String>,
    pub truncated: bool,
    pub note: Option<String>,
}

/// 一个归档 Tab 的视图状态（按路径存在 TabHost 里）。
pub struct ArchiveTabState {
    pub abs_path: PathBuf,
    pub kind: ArchiveKind,
    pub byte_len: u64,
    /// 解析失败时为 `None`，原因在 `error`。
    pub archive: Option<Archive>,
    pub error: Option<String>,
    pub jar: Option<JarSummary>,
    pub apk: Option<ApkSummary>,
    pub aar: Option<AarSummary>,
    pub selected: Option<usize>,
    pub preview: Option<EntryPreview>,
    pub entries_scroll: ScrollHandle,
    pub preview_scroll: ScrollHandle,
}

impl ArchiveTabState {
    /// 打开归档：读中央目录与摘要。文件不存在返回 `None`
    /// （与图片/二进制打开路径一致，静默不建 Tab）；
    /// 结构损坏则建 Tab 并在视图内报错，而不是回落二进制卡。
    pub fn load(abs_path: PathBuf, kind: ArchiveKind) -> Option<Self> {
        let byte_len = std::fs::metadata(&abs_path).ok()?.len();
        let mut state = Self {
            abs_path,
            kind,
            byte_len,
            archive: None,
            error: None,
            jar: None,
            apk: None,
            aar: None,
            selected: None,
            preview: None,
            entries_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
        };
        let parsed = std::fs::File::open(&state.abs_path)
            .map_err(|e| e.to_string())
            .and_then(|mut file| {
                let archive = parse_archive(&mut file, byte_len).map_err(|e| e.to_string())?;
                let (jar, apk, aar) = match kind {
                    ArchiveKind::Jar => {
                        (Some(archive.jar_summary(&mut file, byte_len)), None, None)
                    }
                    ArchiveKind::Apk => {
                        (None, Some(archive.apk_summary(&mut file, byte_len)), None)
                    }
                    ArchiveKind::Aar => {
                        (None, None, Some(archive.aar_summary(&mut file, byte_len)))
                    }
                    ArchiveKind::Zip => (None, None, None),
                };
                Ok((archive, jar, apk, aar))
            });
        match parsed {
            Ok((archive, jar, apk, aar)) => {
                state.archive = Some(archive);
                state.jar = jar;
                state.apk = apk;
                state.aar = aar;
                state.select_default_preview();
            }
            Err(message) => state.error = Some(message),
        }
        Some(state)
    }

    /// 默认预览：JAR 选 MANIFEST.MF；APK 展示 dex 类列表；
    /// AAR 选文本 AndroidManifest.xml；ZIP 选第一个文本条目。
    /// 都没有则只展示摘要与列表。
    fn select_default_preview(&mut self) {
        let Some(archive) = &self.archive else { return };
        match self.kind {
            ArchiveKind::Jar => {
                if let Some(idx) = archive.find("META-INF/MANIFEST.MF") {
                    self.select_entry(idx);
                }
            }
            ArchiveKind::Apk => {
                if let Some(apk) = &self.apk {
                    let mut lines = Vec::new();
                    for dex in &apk.dexes {
                        lines.push(format!(
                            "{} · {} {}",
                            dex.name,
                            dex.class_count,
                            tr("classes", "个类")
                        ));
                        lines.extend(dex.classes.iter().cloned());
                        if dex.class_count > dex.classes.len() {
                            lines.push(tr("… (class list truncated)", "…（类列表已截断）").into());
                        }
                        lines.push(String::new());
                    }
                    if !lines.is_empty() {
                        self.preview = Some(EntryPreview {
                            name: tr("DEX classes", "DEX 类列表").to_string(),
                            text: Some(lines.join("\n")),
                            truncated: false,
                            note: None,
                        });
                    }
                }
            }
            ArchiveKind::Aar | ArchiveKind::Zip => {
                let manifest = if self.kind == ArchiveKind::Aar {
                    archive.find("AndroidManifest.xml")
                } else {
                    None
                };
                let idx = manifest.or_else(|| {
                    archive
                        .entries
                        .iter()
                        .position(|e| !e.is_dir && is_text_entry_name(&e.name))
                });
                if let Some(idx) = idx {
                    self.select_entry(idx);
                }
            }
        }
    }

    /// 选中条目并生成预览。目录、路径穿越、非文本条目
    /// 只展示说明，不读取内容。
    pub fn select_entry(&mut self, index: usize) {
        let Some(archive) = &self.archive else { return };
        let Some(entry) = archive.entries.get(index) else {
            return;
        };
        self.selected = Some(index);
        let name = entry.name.clone();
        if entry.is_dir {
            self.preview = Some(EntryPreview {
                name,
                text: None,
                truncated: false,
                note: Some(tr("Directory entry", "目录条目").to_string()),
            });
            return;
        }
        if entry.unsafe_path {
            self.preview = Some(EntryPreview {
                name,
                text: None,
                truncated: false,
                note: Some(
                    tr(
                        "Entry path escapes the archive root; preview refused",
                        "条目路径越出归档根目录，已拒绝预览",
                    )
                    .to_string(),
                ),
            });
            return;
        }
        if !is_text_entry_name(&name) {
            self.preview = Some(EntryPreview {
                name,
                text: None,
                truncated: false,
                note: Some(format!(
                    "{} · {}",
                    tr("Binary entry, no text preview", "二进制条目，无文本预览"),
                    format_byte_size(entry.size)
                )),
            });
            return;
        }
        let read = std::fs::File::open(&self.abs_path)
            .map_err(|e| e.to_string())
            .and_then(|mut file| {
                archive
                    .read_entry(&mut file, self.byte_len, index, TEXT_PREVIEW_BYTES)
                    .map_err(|e| e.to_string())
            });
        self.preview = Some(match read {
            Ok(read) => match decode_text_preview(&read.bytes) {
                Some(text) => EntryPreview {
                    name,
                    text: Some(text),
                    truncated: read.truncated,
                    note: None,
                },
                None => EntryPreview {
                    name,
                    text: None,
                    truncated: read.truncated,
                    note: Some(tr("Entry content is not text", "条目内容不是文本").to_string()),
                },
            },
            Err(message) => EntryPreview {
                name,
                text: None,
                truncated: false,
                note: Some(format!(
                    "{}: {message}",
                    tr("Could not read entry", "无法读取条目")
                )),
            },
        });
    }

    /// 顶部信息行：`JAR · 12.3 KiB · 42 entries`。
    pub fn header_label(&self) -> String {
        let mut parts = vec![
            format!("{} {}", self.kind.label(), tr("archive", "归档")),
            format_byte_size(self.byte_len),
        ];
        if let Some(archive) = &self.archive {
            parts.push(format!(
                "{} {}",
                archive.total_entries,
                tr("entries", "个条目")
            ));
        }
        parts.join(" · ")
    }

    /// 摘要卡行（标签、值），供渲染与单测共用。
    pub fn summary_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(jar) = &self.jar {
            for (key, value) in jar.manifest_attrs.iter().take(12) {
                rows.push((key.clone(), value.clone()));
            }
            rows.push((tr("Classes", "类").to_string(), jar.class_count.to_string()));
            if !jar.signature_files.is_empty() {
                rows.push((
                    tr("Signatures", "签名文件").to_string(),
                    jar.signature_files.join(", "),
                ));
            }
        }
        if let Some(apk) = &self.apk {
            if let Some(manifest) = &apk.manifest {
                if let Some(package) = &manifest.package {
                    rows.push((tr("Package", "包名").to_string(), package.clone()));
                }
                let version = match (manifest.version_name.as_deref(), manifest.version_code) {
                    (Some(name), Some(code)) => Some(format!("{name} ({code})")),
                    (Some(name), None) => Some(name.to_string()),
                    (None, Some(code)) => Some(code.to_string()),
                    (None, None) => None,
                };
                if let Some(version) = version {
                    rows.push((tr("Version", "版本").to_string(), version));
                }
                let sdk = match (manifest.min_sdk, manifest.target_sdk) {
                    (Some(min), Some(target)) => Some(format!("min {min} · target {target}")),
                    (Some(min), None) => Some(format!("min {min}")),
                    (None, Some(target)) => Some(format!("target {target}")),
                    (None, None) => None,
                };
                if let Some(sdk) = sdk {
                    rows.push(("SDK".to_string(), sdk));
                }
                rows.push((
                    tr("Components", "组件").to_string(),
                    format!(
                        "{} {} · {} {} · {} {} · {} {}",
                        manifest.activities,
                        tr("activities", "Activity"),
                        manifest.services,
                        tr("services", "Service"),
                        manifest.receivers,
                        tr("receivers", "Receiver"),
                        manifest.providers,
                        tr("providers", "Provider"),
                    ),
                ));
                if !manifest.permissions.is_empty() {
                    let shown: Vec<&str> = manifest
                        .permissions
                        .iter()
                        .take(8)
                        .map(String::as_str)
                        .collect();
                    let mut value = shown.join(", ");
                    if manifest.permissions.len() > shown.len() {
                        value.push_str(&format!(
                            " … (+{})",
                            manifest.permissions.len() - shown.len()
                        ));
                    }
                    rows.push((tr("Permissions", "权限").to_string(), value));
                }
            }
            if !apk.dexes.is_empty() {
                let total: usize = apk.dexes.iter().map(|d| d.class_count).sum();
                rows.push((
                    "DEX".to_string(),
                    format!(
                        "{} · {} {}",
                        apk.dexes
                            .iter()
                            .map(|d| d.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        total,
                        tr("classes", "个类")
                    ),
                ));
            }
            if !apk.native_libs.is_empty() {
                rows.push((
                    tr("Native libraries", "Native 库").to_string(),
                    apk.native_libs.join(", "),
                ));
            }
        }
        if let Some(aar) = &self.aar {
            if let Some(package) = &aar.package {
                rows.push((tr("Package", "包名").to_string(), package.clone()));
            }
            rows.push((
                "classes.jar".to_string(),
                match aar.classes_jar_size {
                    Some(size) => format_byte_size(size),
                    None => tr("missing", "缺失").to_string(),
                },
            ));
            rows.push((
                tr("Resources", "资源文件").to_string(),
                aar.resource_count.to_string(),
            ));
            if !aar.native_libs.is_empty() {
                rows.push((
                    tr("Native libraries", "Native 库").to_string(),
                    aar.native_libs.join(", "),
                ));
            }
            if aar.has_r_txt {
                rows.push(("R.txt".to_string(), tr("present", "有").to_string()));
            }
        }
        rows
    }
}

/// 渲染归档 Tab 主体（Tab 条由 TabHost 绘制）。
pub fn render_archive(
    state: &ArchiveTabState,
    colors: &FlintEditColors,
    cx: &mut Context<TabHost>,
) -> AnyElement {
    let mut page = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .p(px(theme::SPACE_4))
        .gap(px(theme::SPACE_3))
        .child(
            div()
                .text_size(px(theme::ui_font_size()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(state.header_label()),
        );

    if let Some(error) = &state.error {
        page = page.child(group_card(
            vec![
                card_section_title(tr("Could not parse archive", "无法解析归档"), colors)
                    .into_any_element(),
                div()
                    .text_size(px(theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(error.clone())
                    .into_any_element(),
            ],
            colors,
        ));
        return page.into_any_element();
    }

    let rows = state.summary_rows();
    if !rows.is_empty() {
        let mut children: Vec<AnyElement> =
            vec![card_section_title(tr("Summary", "摘要"), colors).into_any_element()];
        for (label, value) in rows {
            children.push(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(theme::SPACE_3))
                    .text_size(px(theme::ui_font_size()))
                    .child(
                        div()
                            .w(px(170.))
                            .flex_shrink_0()
                            .text_color(colors.text_muted)
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(colors.text)
                            .child(value),
                    )
                    .into_any_element(),
            );
        }
        page = page.child(group_card(children, colors));
    }

    let Some(archive) = &state.archive else {
        return page.into_any_element();
    };

    // 条目列表卡：名称 + 大小，选中行高亮，点击切换预览。
    let mut list = div()
        .id("archive-entries")
        .flex()
        .flex_col()
        .w(px(340.))
        .flex_shrink_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.entries_scroll)
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(colors.border_subtle)
        .bg(colors.surface_card)
        .p(px(theme::SPACE_2));
    for (index, entry) in archive
        .entries
        .iter()
        .take(MAX_RENDERED_ENTRIES)
        .enumerate()
    {
        let selected = state.selected == Some(index);
        let name_color = if entry.unsafe_path {
            colors.vcs_deleted
        } else if entry.is_dir {
            colors.text_muted
        } else {
            colors.text
        };
        list = list.child(
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "archive-entry-{index}"
                ))))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_2))
                .px(px(theme::SPACE_2))
                .py(px(theme::SPACE_1))
                .rounded(px(theme::RADIUS_MD))
                .cursor_pointer()
                .when(selected, |d| d.bg(colors.surface_active))
                .hover(|style| style.bg(colors.surface_hover))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(name_color)
                        .child(entry.name.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(if entry.is_dir {
                            tr("dir", "目录").to_string()
                        } else {
                            format_byte_size(entry.size)
                        }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_archive_entry(index, cx);
                })),
        );
    }
    if archive.entries.len() > MAX_RENDERED_ENTRIES || archive.entries_truncated {
        list = list.child(
            div()
                .px(px(theme::SPACE_2))
                .py(px(theme::SPACE_1))
                .text_size(px(theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(format!(
                    "{} {} / {} {}",
                    tr("Showing first", "仅显示前"),
                    MAX_RENDERED_ENTRIES.min(archive.entries.len()),
                    archive.total_entries,
                    tr("entries", "个条目"),
                )),
        );
    }

    // 预览卡：标题 + 等宽文本（或说明）。
    let mut preview_children: Vec<AnyElement> = Vec::new();
    match &state.preview {
        Some(preview) => {
            preview_children
                .push(card_section_title(preview.name.clone(), colors).into_any_element());
            if let Some(text) = &preview.text {
                let mono = theme::mono_font_family(cx);
                let mut body = div()
                    .flex()
                    .flex_col()
                    .font_family(mono)
                    .text_size(px(theme::editor_font_size_sm()))
                    .text_color(colors.text);
                for line in text.lines().take(2000) {
                    body = body.child(div().whitespace_nowrap().child(if line.is_empty() {
                        " ".to_string()
                    } else {
                        line.to_string()
                    }));
                }
                preview_children.push(body.into_any_element());
                if preview.truncated {
                    preview_children.push(
                        div()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(tr("… (preview truncated)", "…（预览已截断）"))
                            .into_any_element(),
                    );
                }
            }
            if let Some(note) = &preview.note {
                preview_children.push(
                    div()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(colors.text_muted)
                        .child(note.clone())
                        .into_any_element(),
                );
            }
        }
        None => {
            preview_children.push(
                div()
                    .text_size(px(theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(tr("Select a text entry to preview", "选择文本条目预览"))
                    .into_any_element(),
            );
        }
    }
    let preview = div()
        .id("archive-preview")
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&state.preview_scroll)
        .child(group_card(preview_children, colors).flex_1());

    page.child(
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .gap(px(theme::SPACE_3))
            .child(list)
            .child(preview),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::archive::{AndroidManifest, DexSummary};

    fn state(kind: ArchiveKind) -> ArchiveTabState {
        ArchiveTabState {
            abs_path: PathBuf::from("/nonexistent/demo.jar"),
            kind,
            byte_len: 2048,
            archive: None,
            error: None,
            jar: None,
            apk: None,
            aar: None,
            selected: None,
            preview: None,
            entries_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
        }
    }

    #[test]
    fn header_and_jar_summary_rows() {
        let mut state = state(ArchiveKind::Jar);
        state.jar = Some(JarSummary {
            manifest_attrs: vec![("Main-Class".into(), "com.example.Main".into())],
            class_count: 3,
            signature_files: vec!["META-INF/DEMO.SF".into()],
        });
        assert!(state.header_label().starts_with("JAR archive · 2.0 KiB"));
        let rows = state.summary_rows();
        assert!(rows.contains(&("Main-Class".to_string(), "com.example.Main".to_string())));
        assert!(rows.contains(&("Classes".to_string(), "3".to_string())));
    }

    #[test]
    fn apk_summary_rows() {
        let mut state = state(ArchiveKind::Apk);
        state.apk = Some(ApkSummary {
            manifest: Some(AndroidManifest {
                package: Some("com.example.demo".into()),
                version_code: Some(42),
                version_name: Some("1.2.3".into()),
                min_sdk: Some(24),
                target_sdk: Some(34),
                permissions: vec!["android.permission.INTERNET".into()],
                activities: 2,
                services: 1,
                receivers: 0,
                providers: 0,
            }),
            dexes: vec![DexSummary {
                name: "classes.dex".into(),
                class_count: 5,
                classes: vec!["Lcom/example/Main;".into()],
                unreadable: false,
            }],
            native_libs: vec!["lib/arm64-v8a/libdemo.so".into()],
        });
        let rows = state.summary_rows();
        assert!(rows.contains(&("Package".to_string(), "com.example.demo".to_string())));
        assert!(rows.contains(&("Version".to_string(), "1.2.3 (42)".to_string())));
        assert!(rows.contains(&("SDK".to_string(), "min 24 · target 34".to_string())));
        assert!(rows
            .iter()
            .any(|(k, v)| k == "DEX" && v.contains("5 classes")));
    }
    #[test]
    fn aar_summary_rows() {
        let mut state = state(ArchiveKind::Aar);
        state.aar = Some(AarSummary {
            package: Some("com.example.lib".into()),
            classes_jar_size: Some(2048),
            resource_count: 2,
            native_libs: vec!["jni/arm64-v8a/libdemo.so".into()],
            has_r_txt: true,
        });
        assert!(state.header_label().starts_with("AAR archive"));
        let rows = state.summary_rows();
        assert!(rows.contains(&("Package".to_string(), "com.example.lib".to_string())));
        assert!(rows.contains(&("classes.jar".to_string(), "2.0 KiB".to_string())));
        assert!(rows.contains(&("Resources".to_string(), "2".to_string())));
        assert!(rows.contains(&("R.txt".to_string(), "present".to_string())));
    }
}
