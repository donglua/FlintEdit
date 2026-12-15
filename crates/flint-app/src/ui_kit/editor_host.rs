//! 后缀语言映射与大文件安全降级。
//!
//! 两件事都必须在**打开文件之前**决定，所以集中在这里而不是散在 Tab 代码里：
//!
//! 1. **语言映射**：`.json` 走 `gpui-component` 自带的 `tree-sitter-json`，
//!    `.jsonc` / `.json5` 走 `"javascript"`，`.ets` 走 `"typescript"`。
//! 2. **大文件降级**：超过 5MB 或单行超过 10,000 字节时强制关闭
//!    Tree-sitter 高亮与代码折叠。这不是体验取舍而是稳定性底线——
//!    Tree-sitter 在主线程解析超大文件会直接卡死窗口。

use flint_core::text::encoding::{DecodedText, LargeFileGuard};

/// 进入 `LargeFileMode` 的体积阈值：5MB。
pub const LARGE_FILE_BYTES: usize = 5 * 1024 * 1024;
/// 触发降级的单行字节阈值：10,000 字节。
///
/// 压缩过的 JSON、base64 数据块、webpack 打包产物都会命中这条。
/// 这类文件的「一行」可能上百万字节，Tree-sitter 与等宽渲染都会爆。
pub const OVERLONG_LINE_BYTES: usize = 10_000;

/// 单个缓冲区在 UI 侧需要的打开策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenPolicy {
    /// 传给 `EditorState::language` 的语言名；`None` 表示纯文本。
    pub language: Option<&'static str>,
    /// 是否启用代码折叠。
    pub folding: bool,
    /// 是否进入大文件安全模式。
    pub large_file: bool,
    /// 为何降级；用于状态栏提示。`None` 表示正常。
    pub degrade_reason: Option<&'static str>,
}

impl OpenPolicy {
    pub fn is_degraded(&self) -> bool {
        self.degrade_reason.is_some()
    }
}

/// 路径 → Tree-sitter 语言名。
///
/// 返回 `None` 表示该后缀没有可用语法，编辑器应退化为纯文本。
///
/// 关于 `.json` / `.jsonc` / `.json5`：`.json` 走 `gpui-component` 自带
/// `tree-sitter-json`；`.jsonc` 允许注释、`.json5` 允许注释 / 单引号字符串 /
/// 无引号键 / 尾随逗号，均会令 json 语法报错，因此走 `"javascript"`；
/// `.ets` 走 `"typescript"`。
///
/// **「高亮」与「符号」是两张独立的表**（决策 #7 / #8 / #9）。本函数只回答
/// 「用哪个语法上色」，与 `flint_core::symbols::Lang::from_path` 的判定
/// **不需要一致**：后者只认带 `tags.scm` 的 grammar。因此这里的返回值
/// 可以多出 yaml / bash / markdown / kotlin 这些仅能高亮的语言——它们
/// 能上色但没有定义索引，F12 在那些文件里会如实报「未找到定义」。
pub fn language_for_path(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    // 无扩展名的构建文件按文件名判定。
    match name {
        "Makefile" | "makefile" | "GNUmakefile" => return Some("make"),
        "CMakeLists.txt" => return Some("cmake"),
        "Dockerfile" => return Some("bash"),
        // Gradle wrapper 启动脚本为 POSIX shell 脚本，无扩展名。
        "gradlew" => return Some("bash"),
        _ => {}
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    let lang = match ext.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" | "ets" | "arkts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        // `gpui-component 0.13.0` 的 `tree-sitter` feature 本身就依赖
        // `tree-sitter-json 0.24.8`（见其 Cargo.toml.orig 第 26 行），
        // 因此 `"json"` 是真实可用的语法名，不必退化成 javascript。
        // `.jsonc` / `.json5` 仍走 javascript：两者允许注释（JSON5 另有
        // 单引号字符串、无引号键与尾随逗号），json 语法会报错。
        "json" => "json",
        "jsonc" | "json5" => "javascript",
        "toml" => "toml",
        // ---- RFC-004 P1 语言扩展（决策 #7 第一批）----
        //
        // python 带 `tags.scm`，高亮 + 符号两者都有。
        "py" | "pyi" => "python",
        // yaml / bash / markdown 只有 `highlights.scm`，**只做高亮**。
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        "md" | "markdown" => "markdown",
        // ---- 第二批（决策 #8）----
        //
        // java / swift 带 `tags.scm`；kotlin 只有高亮。
        "java" => "java",
        "swift" => "swift",
        // ---- 常用语言补齐（仅高亮，不进符号索引）----
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" => "cpp",
        "html" | "htm" => "html",
        // scss/less 无专用 grammar，css 语法覆盖选择器/属性/值，作降级。
        "css" | "scss" | "less" => "css",
        // xml 无专用 grammar：html 语法覆盖标签/属性/注释，作降级上色；
        // svg/plist/xsl/xsd 同为 XML 文本，一并走此降级。
        "xml" | "xsl" | "xsd" | "svg" | "plist" => "html",
        // groovy/gradle 无专用 grammar：语法与 Java 接近（类/方法/字符串/
        // 注释/注解），映射到 java 降级；闭包等 Groovy 专有构造不上色
        // 或按 Java 规则近似，不硬造解析器。
        "groovy" | "gradle" | "gvy" | "gy" | "gsh" => "java",
        // kotlin 专用 grammar 默认启用（门禁放宽后，见 Cargo.toml）。
        "kt" | "kts" | "ktm" => "kotlin",
        // ---- 语言覆盖扩充：组件库既有 grammar 全量启用（仅高亮）----
        "proto" => "proto",
        "lua" => "lua",
        "zig" => "zig",
        // 大表 grammar 不默认启用（见 Cargo.toml），近似降级：
        // csharp/scala 与 Java 同为 C 系；ruby 与 Python 同为脚本系；
        // php 模板以 HTML 为主；sql/elixir 无近似语法，走纯文本。
        "cs" | "csx" | "scala" | "sc" | "sbt" => "java",
        "rb" | "rake" | "gemspec" => "python",
        "php" => "html",
        "graphql" | "gql" => "graphql",
        "astro" => "astro",
        "svelte" => "svelte",
        "ejs" => "ejs",
        "erb" => "erb",
        "cmake" => "cmake",
        "mk" => "make",
        "diff" | "patch" => "diff",
        // 无专用 grammar 的合理降级：vue 单文件组件以模板为主走 html；
        // dart 语法与 Java 同为 C 系（类/方法/字符串/注释/注解），
        // 映射 java 近似上色，专有构造不上色，优于纯文本。
        "vue" => "html",
        "dart" => "java",
        // 配置类文本走 toml 近似（键值/节/注释可上色）。
        "ini" | "conf" | "properties" | "env" => "toml",
        // 无专用语法时的合理回退：纯文本比乱高亮好。
        // dart 暂缓（决策 #9）：gpui-kit 0.13 无对应 feature，不在此映射，
        // 落进 `None` 走纯文本而不是标一个不存在的语法名。
        _ => return None,
    };
    Some(lang)
}

/// 依据内核解码结果推导打开策略。
///
/// `decoded.guard` 已由 `flint_core::text::encoding::detect_encoding` 算好
/// （体积与最长行），这里只做「策略映射」，不重复读盘。
pub fn policy_for(path: &str, decoded: &DecodedText) -> OpenPolicy {
    policy_for_guard(path, decoded.guard)
}

/// 只依赖 [`LargeFileGuard`] 的策略推导，便于单测与「无内容预览」场景。
pub fn policy_for_guard(path: &str, guard: LargeFileGuard) -> OpenPolicy {
    if guard.large_file_mode {
        return OpenPolicy {
            language: None,
            folding: false,
            large_file: true,
            degrade_reason: Some("大文件模式：已关闭高亮与折叠"),
        };
    }
    if guard.has_overlong_line {
        return OpenPolicy {
            language: None,
            folding: false,
            large_file: true,
            degrade_reason: Some("存在超长行：已关闭高亮与折叠"),
        };
    }
    OpenPolicy {
        language: language_for_path(path),
        folding: true,
        large_file: false,
        degrade_reason: None,
    }
}

/// 体积与最长行的手工预判。
///
/// 用于**还没解码**时的快速分流（例如 Quick Open 预览、超大文件直接拒绝
/// 富功能渲染）。避免为了判断大小而把 100MB 文件读进内存。
pub fn should_degrade_now(byte_len: usize, longest_line_bytes: usize) -> bool {
    byte_len > LARGE_FILE_BYTES || longest_line_bytes > OVERLONG_LINE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::text::encoding::{detect_encoding, EncodingChoice, LineEnding};

    fn guard(large: bool, overlong: bool) -> LargeFileGuard {
        LargeFileGuard {
            large_file_mode: large,
            has_overlong_line: overlong,
            byte_len: 0,
            longest_line_bytes: 0,
        }
    }

    #[test]
    fn maps_known_extensions() {
        assert_eq!(language_for_path("src/main.rs"), Some("rust"));
        assert_eq!(language_for_path("a/b/c.ts"), Some("typescript"));
        assert_eq!(language_for_path("x.tsx"), Some("tsx"));
        assert_eq!(language_for_path("x.js"), Some("javascript"));
        assert_eq!(language_for_path("Cargo.toml"), Some("toml"));
        assert_eq!(language_for_path("x.ets"), Some("typescript"));
    }

    /// `tree-sitter-json` 由 gpui-component 的 `tree-sitter` feature 带入，
    /// 因此 `.json` 用原生 json 语法。
    #[test]
    fn json_uses_native_grammar_and_jsonc_falls_back() {
        assert_eq!(language_for_path("package.json"), Some("json"));
        // JSONC 允许注释，json 语法解析会报错，因此走 javascript。
        assert_eq!(language_for_path("tsconfig.jsonc"), Some("javascript"));
        // JSON5 另有单引号字符串、无引号键与尾随逗号，同样走 javascript。
        assert_eq!(language_for_path("config.json5"), Some("javascript"));
        assert_eq!(language_for_path("a/b/Config.JSON5"), Some("javascript"));
    }

    #[test]
    fn unknown_extensions_are_plain_text() {
        assert_eq!(language_for_path("README"), None);
        assert_eq!(language_for_path("LICENSE"), None);
        assert_eq!(language_for_path("a/b/"), None);
    }

    /// 第一批语言扩展（决策 #7）：四个都必须能上色。
    ///
    /// 这条断言守的是 gpui-kit 的 feature 开关——值本身对，但 Cargo.toml
    /// 里漏掉 `tree-sitter-yaml` 之类的 feature 时，`EditorState::language("yaml")`
    /// 会静默退化成纯文本，测试却仍然绿。因此这里同时钉住「名字」。
    #[test]
    fn first_batch_languages_are_highlighted() {
        assert_eq!(language_for_path("a/b/main.py"), Some("python"));
        assert_eq!(language_for_path("typings.pyi"), Some("python"));
        assert_eq!(language_for_path("config.yaml"), Some("yaml"));
        assert_eq!(language_for_path("ci.yml"), Some("yaml"));
        assert_eq!(language_for_path("run.sh"), Some("bash"));
        assert_eq!(language_for_path("hook.zsh"), Some("bash"));
        assert_eq!(language_for_path("NOTES.md"), Some("markdown"));
        assert_eq!(language_for_path("a/b/README.markdown"), Some("markdown"));
    }

    /// 第二批语言扩展（决策 #8）。
    #[test]
    fn second_batch_languages_are_highlighted() {
        assert_eq!(language_for_path("Main.java"), Some("java"));
        assert_eq!(language_for_path("App.swift"), Some("swift"));
        // kotlin 专用 grammar 默认启用。
        assert_eq!(language_for_path("Main.kt"), Some("kotlin"));
        assert_eq!(language_for_path("build.gradle.kts"), Some("kotlin"));
    }

    /// 常用语言补齐：go / c / cpp / html / css 用专用 grammar；
    /// xml 与 groovy/gradle 无专用 grammar，走降级映射。
    #[test]
    fn common_languages_are_highlighted_or_degraded() {
        assert_eq!(language_for_path("main.go"), Some("go"));
        assert_eq!(language_for_path("main.c"), Some("c"));
        assert_eq!(language_for_path("header.h"), Some("c"));
        assert_eq!(language_for_path("main.cpp"), Some("cpp"));
        assert_eq!(language_for_path("main.cc"), Some("cpp"));
        assert_eq!(language_for_path("header.hpp"), Some("cpp"));
        assert_eq!(language_for_path("index.html"), Some("html"));
        assert_eq!(language_for_path("style.css"), Some("css"));
        assert_eq!(language_for_path("style.scss"), Some("css"));
        // 降级映射：xml 系走 html，groovy/gradle 走 java。
        assert_eq!(language_for_path("AndroidManifest.xml"), Some("html"));
        assert_eq!(language_for_path("icon.svg"), Some("html"));
        assert_eq!(language_for_path("build.gradle"), Some("java"));
        assert_eq!(language_for_path("settings.gradle"), Some("java"));
        assert_eq!(language_for_path("Main.groovy"), Some("java"));
        // tsx 依赖 tree-sitter-tsx feature（与 typescript 同 crate）。
        assert_eq!(language_for_path("App.tsx"), Some("tsx"));
        assert_eq!(language_for_path("App.jsx"), Some("javascript"));
        assert_eq!(language_for_path("main.mjs"), Some("javascript"));
        assert_eq!(language_for_path("main.mts"), Some("typescript"));
        assert_eq!(language_for_path("Page.ets"), Some("typescript"));
    }

    /// dart 无专用 grammar（决策 #9）：映射 java 近似上色。
    #[test]
    fn dart_falls_back_to_java_until_a_dedicated_grammar_exists() {
        assert_eq!(language_for_path("main.dart"), Some("java"));
    }

    #[test]
    fn expanded_languages_are_highlighted() {
        for (path, lang) in [
            ("Main.kt", "kotlin"),
            ("build.gradle.kts", "kotlin"),
            ("msg.proto", "proto"),
            ("Program.cs", "java"),
            ("init.lua", "lua"),
            ("app.rb", "python"),
            ("index.php", "html"),
            ("Main.scala", "java"),
            ("main.zig", "zig"),
            ("schema.graphql", "graphql"),
            ("Page.astro", "astro"),
            ("App.svelte", "svelte"),
            ("view.ejs", "ejs"),
            ("view.erb", "erb"),
            ("x.cmake", "cmake"),
            ("rules.mk", "make"),
            ("fix.patch", "diff"),
            ("App.vue", "html"),
            ("Page.arkts", "typescript"),
            ("app.ini", "toml"),
            ("Makefile", "make"),
            ("CMakeLists.txt", "cmake"),
            ("Dockerfile", "bash"),
            ("gradlew", "bash"),
            ("a/b/gradlew", "bash"),
        ] {
            assert_eq!(language_for_path(path), Some(lang), "{path}");
        }
    }

    /// 「高亮」与「符号」是两张独立的表，覆盖范围刻意不同（决策 #7 / #8）。
    ///
    /// 这个测试把那条区别钉死：yaml / bash / markdown / kotlin 能上色但
    /// **不进**符号索引；python / java / swift 两者都有。将来若有人「顺手」
    /// 把 kotlin 加进 `Lang::from_path` 以为能跳转，这条会说明它本就不该。
    #[test]
    fn highlight_coverage_is_wider_than_symbol_coverage() {
        use flint_core::symbols::Lang;

        // 只高亮，不做符号。kotlin 另受 feature 控制，单独断言。
        for path in ["cfg.yaml", "run.sh", "NOTES.md"] {
            assert!(language_for_path(path).is_some(), "{path} 应该能高亮");
            assert_eq!(Lang::from_path(path), None, "{path} 不该进符号索引");
        }
        // kotlin 无论高亮开关如何，都**不进**符号索引（无 tags.scm）。
        assert_eq!(Lang::from_path("Main.kt"), None, "kotlin 永远没有符号索引");

        // 高亮 + 符号。
        for path in ["main.py", "Main.java", "App.swift", "main.rs"] {
            assert!(language_for_path(path).is_some(), "{path} 应该能高亮");
            assert!(Lang::from_path(path).is_some(), "{path} 应该能进符号索引");
        }
    }

    #[test]
    fn extension_match_is_case_insensitive() {
        assert_eq!(language_for_path("MAIN.RS"), Some("rust"));
        assert_eq!(language_for_path("Package.JSON"), Some("json"));
    }

    #[test]
    fn large_file_disables_language_and_folding() {
        let p = policy_for_guard("src/big.rs", guard(true, false));
        assert!(p.large_file);
        assert_eq!(p.language, None, "大文件必须关掉高亮");
        assert!(!p.folding, "大文件必须关掉折叠");
        assert!(p.is_degraded());
    }

    #[test]
    fn overlong_line_disables_language_and_folding() {
        let p = policy_for_guard("src/min.js", guard(false, true));
        assert!(p.large_file);
        assert_eq!(p.language, None);
        assert!(!p.folding);
    }

    #[test]
    fn normal_file_keeps_language_and_folding() {
        let p = policy_for_guard("src/main.rs", guard(false, false));
        assert!(!p.large_file);
        assert_eq!(p.language, Some("rust"));
        assert!(p.folding);
        assert!(!p.is_degraded());
    }

    #[test]
    fn thresholds_degrade_at_the_right_boundary() {
        // 恰好等于阈值不降级，超过才降级——边界写反会导致 5MB 文件全部走纯文本。
        assert!(!should_degrade_now(LARGE_FILE_BYTES, OVERLONG_LINE_BYTES));
        assert!(should_degrade_now(LARGE_FILE_BYTES + 1, 0));
        assert!(should_degrade_now(0, OVERLONG_LINE_BYTES + 1));
    }

    /// 与内核解码链路对齐：真实超长行内容必须被判为降级。
    #[test]
    fn policy_follows_core_decoding_guard() {
        let big_line = "x".repeat(OVERLONG_LINE_BYTES + 10);
        let decoded = detect_encoding(big_line.as_bytes(), None);
        assert!(decoded.guard.has_overlong_line, "内核应标记超长行");

        let p = policy_for("min.js", &decoded);
        assert_eq!(p.language, None);
        assert!(p.is_degraded());
    }

    /// 正常小文件的策略不应被内核 guard 误判。
    #[test]
    fn normal_text_keeps_rust_highlighting() {
        let decoded = detect_encoding(b"fn main() {}\n", None);
        assert_eq!(decoded.encoding, EncodingChoice::Utf8);
        assert_eq!(decoded.line_ending, LineEnding::Lf);
        let p = policy_for("src/main.rs", &decoded);
        assert_eq!(p.language, Some("rust"));
        assert!(!p.is_degraded());
    }
}
