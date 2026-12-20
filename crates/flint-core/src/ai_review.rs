//! AI 代码审查纯内核：diff 噪声过滤、预算截断、严格 JSON prompt 构建、
//! 容错响应解析与严重度归一化。
//!
//! 本模块零网络、零 UI、零新增依赖，独立于 `crate::ai` 的 Commit
//! 信息生成路径（不改动现有 `build_commit_prompt` 与 `truncate_diff`）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai::{infer_language, AiSettings, CommitLanguage};

/// 默认审查 diff 字符预算（保守上限，兼顾上下文窗口与响应延迟）。
pub const DEFAULT_REVIEW_MAX_CHARS: usize = 24_000;

/// 纯文本 fallback 单条摘要最大字符数。
const FALLBACK_MAX_CHARS: usize = 600;

/// 单文件首段超预算时，为尾部截断说明预留的字符数。
const TRUNCATION_NOTE_RESERVE_CHARS: usize = 120;

/// 已知锁文件名（跨生态保守白名单，避免误伤源码）。
const LOCKFILE_NAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "Gemfile.lock",
    "composer.lock",
    "poetry.lock",
    "go.sum",
    "flake.lock",
    "uv.lock",
    "Podfile.lock",
];

/// 审查发现的严重度（按 Bug > Risk > Nit 排序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ReviewSeverity {
    Bug,
    Risk,
    Nit,
}

impl ReviewSeverity {
    /// 将模型输出的各种写法归一化为三档严重度。
    pub fn from_label(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bug" | "error" | "critical" | "blocker" | "high" | "defect" => Self::Bug,
            "risk" | "warn" | "warning" | "security" | "perf" | "performance" | "medium"
            | "caution" => Self::Risk,
            _ => Self::Nit,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bug => "Bug",
            Self::Risk => "Risk",
            Self::Nit => "Nit",
        }
    }
}

/// 单条 AI 代码审查发现。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: ReviewSeverity,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// 响应解析结果。`used_fallback` 为 `true` 表示模型未返回合法 JSON，
/// 已降级为单条信息性摘要条目（不会 panic）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub findings: Vec<ReviewFinding>,
    pub used_fallback: bool,
}

/// 过滤与截断后的审查 diff。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedReviewDiff {
    pub text: String,
    pub included_files: usize,
    pub skipped_files: usize,
    pub skipped_paths: Vec<String>,
    pub omitted_files: usize,
    pub truncated: bool,
}

impl PreparedReviewDiff {
    /// 没有任何可审查的代码变更（全为空或全部被噪声过滤）。
    pub fn is_empty(&self) -> bool {
        self.included_files == 0 || self.text.trim().is_empty()
    }
}

/// 判断路径是否为应跳过的噪声文件（锁文件、压缩/映射/生成产物）。
pub fn is_noise_path(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('"');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if LOCKFILE_NAMES.contains(&base) {
        return true;
    }
    let lower = base.to_ascii_lowercase();
    lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".map")
        || lower.ends_with(".pb.go")
        || lower.ends_with(".g.dart")
        || lower.ends_with(".snap")
        || lower.contains(".generated.")
}

/// 从 `diff --git a/... b/...` 头提取新文件路径（无匹配时返回 `None`）。
pub fn extract_diff_header_path(header: &str) -> Option<&str> {
    let rest = header.strip_prefix("diff --git ")?;
    let path = rest.rsplit(" b/").next().unwrap_or(rest).trim();
    let cleaned = path.trim_matches('"');
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// 按 `diff --git ` 行切分 unified diff；忽略空段。
fn split_sections(diff: &str) -> Vec<String> {
    let mut sections: Vec<String> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") || sections.is_empty() {
            sections.push(String::new());
        }
        if let Some(last) = sections.last_mut() {
            last.push_str(line);
            last.push('\n');
        }
    }
    sections.retain(|s| !s.trim().is_empty());
    sections
}

fn is_binary_section(section: &str) -> bool {
    section.contains("\nBinary files ") || section.contains("\nGIT binary patch")
}

/// 过滤二进制 / 锁文件 / 压缩与生成文件，并按字符预算确定性截断。
pub fn prepare_review_diff(diff: &str, max_chars: usize) -> PreparedReviewDiff {
    if diff.trim().is_empty() {
        return PreparedReviewDiff {
            text: String::new(),
            included_files: 0,
            skipped_files: 0,
            skipped_paths: Vec::new(),
            omitted_files: 0,
            truncated: false,
        };
    }

    let sections = split_sections(diff);
    let mut eligible: Vec<(String, String)> = Vec::new();
    let mut skipped_paths: Vec<String> = Vec::new();

    for section in sections {
        let header = section.lines().next().unwrap_or("");
        let path = extract_diff_header_path(header)
            .unwrap_or("unknown")
            .to_string();
        if is_binary_section(&section) || is_noise_path(&path) {
            skipped_paths.push(path);
            continue;
        }
        eligible.push((path, section));
    }

    let mut out = String::new();
    let mut included_files = 0usize;
    let mut omitted_files = 0usize;
    let mut truncated = false;

    for (idx, (_path, section)) in eligible.iter().enumerate() {
        let remaining = eligible.len() - idx;
        let used = out.chars().count();
        let sec_len = section.chars().count();
        if used + sec_len <= max_chars {
            out.push_str(section);
            included_files += 1;
            continue;
        }

        truncated = true;
        if included_files == 0 && max_chars > 0 {
            // 第一份可审查文件即超预算：按行截断，保证 UTF-8 安全且仍保留上下文。
            let budget = max_chars.saturating_sub(TRUNCATION_NOTE_RESERVE_CHARS);
            let mut taken = String::new();
            let mut taken_chars = 0usize;
            for line in section.lines() {
                let line_chars = line.chars().count() + 1;
                if taken_chars + line_chars > budget {
                    break;
                }
                taken.push_str(line);
                taken.push('\n');
                taken_chars += line_chars;
            }
            if !taken.is_empty() {
                out.push_str(&taken);
                included_files = 1;
                omitted_files = remaining.saturating_sub(1);
            } else {
                omitted_files = remaining;
            }
        } else {
            omitted_files = remaining;
        }
        break;
    }

    if truncated {
        out.push_str(&format!(
            "\n[diff truncated: omitted {omitted_files} file(s) due to budget]\n"
        ));
    }

    PreparedReviewDiff {
        text: out,
        included_files,
        skipped_files: skipped_paths.len(),
        skipped_paths,
        omitted_files,
        truncated,
    }
}

/// 构建严格要求 JSON 数组输出的 AI 代码审查 `(system, user)` prompt。
pub fn build_review_prompt(
    settings: &AiSettings,
    prepared: &PreparedReviewDiff,
    recent_titles: &[String],
) -> (String, String) {
    let language = match settings.commit_language {
        CommitLanguage::Auto => infer_language(recent_titles),
        other => other,
    };
    let lang_line = match language {
        CommitLanguage::Chinese => "summary 与 suggestion 字段使用中文。",
        _ => "Write summary and suggestion in English.",
    };

    let mut system = format!(
        "You are a concise, high-signal code reviewer. Inspect the provided git diff and report only real issues.\n\
Output ONLY a compact JSON array (no prose before or after). If there are no issues, output [].\n\
Each item must be a JSON object with keys:\n\
- \"severity\": \"Bug\" | \"Risk\" | \"Nit\"\n\
- \"file\": string (relative path from the diff)\n\
- \"line\": positive integer (new-file line number) or null\n\
- \"summary\": string (one concise sentence explaining the problem)\n\
- \"suggestion\": string or null (brief actionable fix)\n\
{lang_line}"
    );

    let custom = settings.custom_instructions.trim();
    if !custom.is_empty() {
        system.push_str("\nProject notes: ");
        system.push_str(custom);
    }

    let mut user = format!(
        "Review scope: {} included file(s), {} noise file(s) skipped",
        prepared.included_files, prepared.skipped_files
    );
    if prepared.truncated {
        user.push_str(&format!(
            ", {} file(s) omitted (diff truncated)",
            prepared.omitted_files
        ));
    }
    user.push_str(".\n\nDiff:\n");
    user.push_str(&prepared.text);

    (system, user)
}

/// 容错解析模型返回的审查结果。
///
/// 解析顺序：
/// 1. 直接解析 JSON 数组（或 `{"findings": [...]}` 包装对象）
/// 2. 提取 Markdown 代码块围栏（```` ```json ... ``` ```` 或 ```` ``` ... ``` ````）
/// 3. 截取首个 `[` 到末个 `]` 之间的子串
/// 4. 全部失败且存在非空文本时，降级为单条 `Nit` 信息性摘要（`used_fallback: true`）
pub fn parse_review_response(raw: &str) -> ReviewResult {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ReviewResult {
            findings: Vec::new(),
            used_fallback: false,
        };
    }

    if let Some(findings) = try_parse_json_findings(trimmed) {
        return ReviewResult {
            findings,
            used_fallback: false,
        };
    }

    for candidate in extract_fenced_blocks(trimmed) {
        if let Some(findings) = try_parse_json_findings(candidate) {
            return ReviewResult {
                findings,
                used_fallback: false,
            };
        }
    }

    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if start < end {
            if let Some(findings) = try_parse_json_findings(&trimmed[start..=end]) {
                return ReviewResult {
                    findings,
                    used_fallback: false,
                };
            }
        }
    }

    ReviewResult {
        findings: vec![ReviewFinding {
            severity: ReviewSeverity::Nit,
            file: String::new(),
            line: None,
            summary: cap_chars(trimmed, FALLBACK_MAX_CHARS),
            suggestion: None,
        }],
        used_fallback: true,
    }
}

fn try_parse_json_findings(input: &str) -> Option<Vec<ReviewFinding>> {
    let value: Value = serde_json::from_str(input.trim()).ok()?;
    let array = match &value {
        Value::Array(items) => items,
        Value::Object(map) => map.get("findings")?.as_array()?,
        _ => return None,
    };

    let mut findings: Vec<ReviewFinding> = Vec::new();
    for item in array {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let summary = obj
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if summary.is_empty() {
            continue;
        }
        let severity = obj
            .get("severity")
            .and_then(Value::as_str)
            .map(ReviewSeverity::from_label)
            .unwrap_or(ReviewSeverity::Nit);
        let file = obj
            .get("file")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let line = obj
            .get("line")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
            .and_then(|n| usize::try_from(n).ok());
        let suggestion = obj
            .get("suggestion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        findings.push(ReviewFinding {
            severity,
            file,
            line,
            summary: summary.to_string(),
            suggestion,
        });
    }

    findings.sort_by_key(|f| f.severity);
    Some(findings)
}

fn extract_fenced_blocks(input: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = input;
    while let Some(open_idx) = rest.find("```") {
        let after_open = &rest[open_idx + 3..];
        let content_start = match after_open.find('\n') {
            Some(nl) => nl + 1,
            None => break,
        };
        let body = &after_open[content_start..];
        let Some(close_idx) = body.find("```") else {
            break;
        };
        let candidate = body[..close_idx].trim();
        if !candidate.is_empty() {
            blocks.push(candidate);
        }
        rest = &body[close_idx + 3..];
    }
    blocks
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diff(path: &str, body: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\nindex 1111111..2222222 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,2 @@\n-old\n+{body}\n"
        )
    }

    #[test]
    fn empty_diff_returns_empty_prepared_state() {
        let prepared = prepare_review_diff("   \n\t  ", DEFAULT_REVIEW_MAX_CHARS);
        assert!(prepared.is_empty());
        assert_eq!(prepared.included_files, 0);
        assert_eq!(prepared.skipped_files, 0);
        assert_eq!(prepared.omitted_files, 0);
        assert!(!prepared.truncated);
    }

    #[test]
    fn noise_filter_skips_binaries_lockfiles_and_generated_files() {
        let mut diff = String::new();
        diff.push_str(&sample_diff("src/lib.rs", "let x = 1;"));
        diff.push_str(&sample_diff("Cargo.lock", "checksum = \"abc\""));
        diff.push_str(&sample_diff("web/package-lock.json", "{}"));
        diff.push_str(&sample_diff("web/pnpm-lock.yaml", "lockfileVersion: 9"));
        diff.push_str(&sample_diff("web/yarn.lock", "resolved"));
        diff.push_str(&sample_diff("py/poetry.lock", "[[package]]"));
        diff.push_str(&sample_diff("py/uv.lock", "version = 1"));
        diff.push_str(&sample_diff("web/app.min.js", "var a=1;"));
        diff.push_str(&sample_diff("web/app.min.css", "body{}"));
        diff.push_str(&sample_diff("web/app.js.map", "{}"));
        diff.push_str(&sample_diff("proto/api.pb.go", "package pb"));
        diff.push_str(&sample_diff("src/foo.generated.rs", "fn gen() {}"));
        diff.push_str(
            "diff --git a/assets/logo.png b/assets/logo.png\nBinary files a/assets/logo.png and b/assets/logo.png differ\n",
        );

        let prepared = prepare_review_diff(&diff, DEFAULT_REVIEW_MAX_CHARS);
        assert_eq!(prepared.included_files, 1);
        assert_eq!(prepared.skipped_files, 12);
        assert!(!prepared.truncated);
        assert!(prepared.text.contains("src/lib.rs"));
        assert!(!prepared.text.contains("Cargo.lock"));
        assert!(!prepared.text.contains("app.min.js"));
        assert!(!prepared.text.contains("logo.png"));
    }

    #[test]
    fn budget_truncation_omits_trailing_files_deterministically() {
        let a = sample_diff("src/a.rs", &"a".repeat(120));
        let b = sample_diff("src/b.rs", &"b".repeat(120));
        let c = sample_diff("src/c.rs", &"c".repeat(120));
        let diff = format!("{a}{b}{c}");

        let prepared = prepare_review_diff(&diff, a.chars().count() + 10);
        assert!(prepared.truncated);
        assert_eq!(prepared.included_files, 1);
        assert_eq!(prepared.omitted_files, 2);
        assert!(prepared.text.contains("src/a.rs"));
        assert!(!prepared.text.contains("src/b.rs"));
        assert!(prepared.text.contains("omitted 2 file(s)"));
    }

    #[test]
    fn single_oversized_file_truncates_on_utf8_line_boundaries() {
        let body = "中文评论行\n".repeat(40);
        let diff = format!(
            "diff --git a/src/big.rs b/src/big.rs\n--- a/src/big.rs\n+++ b/src/big.rs\n@@ -1,1 +1,40 @@\n{body}"
        );

        let prepared = prepare_review_diff(&diff, 220);
        assert!(prepared.truncated);
        assert_eq!(prepared.included_files, 1);
        assert_eq!(prepared.omitted_files, 0);
        assert!(prepared.text.contains("src/big.rs"));
    }

    #[test]
    fn prompt_builder_includes_schema_language_and_scope() {
        let settings = AiSettings {
            commit_language: CommitLanguage::Chinese,
            custom_instructions: "Avoid unwrap() in production.".into(),
            ..Default::default()
        };
        let prepared = prepare_review_diff(&sample_diff("src/main.rs", "todo!()"), 4000);

        let (sys, user) = build_review_prompt(&settings, &prepared, &[]);
        assert!(sys.contains("\"severity\""));
        assert!(sys.contains("\"file\""));
        assert!(sys.contains("\"line\""));
        assert!(sys.contains("\"summary\""));
        assert!(sys.contains("\"suggestion\""));
        assert!(sys.contains("中文"));
        assert!(sys.contains("Avoid unwrap()"));
        assert!(user.contains("1 included file(s), 0 noise file(s) skipped"));
        assert!(user.contains("src/main.rs"));
    }

    #[test]
    fn parser_handles_clean_json_and_sorts_by_severity() {
        let raw = r#"[
            {"severity":"nit","file":"src/a.rs","line":3,"summary":"Minor naming nit","suggestion":"Rename to count"},
            {"severity":"critical","file":"src/b.rs","line":42,"summary":"Possible panic on None","suggestion":"Use if let"},
            {"severity":"warning","file":"src/c.rs","line":null,"summary":"Unbounded allocation","suggestion":null}
        ]"#;

        let parsed = parse_review_response(raw);
        assert!(!parsed.used_fallback);
        assert_eq!(parsed.findings.len(), 3);
        assert_eq!(parsed.findings[0].severity, ReviewSeverity::Bug);
        assert_eq!(parsed.findings[0].file, "src/b.rs");
        assert_eq!(parsed.findings[0].line, Some(42));
        assert_eq!(parsed.findings[1].severity, ReviewSeverity::Risk);
        assert_eq!(parsed.findings[1].line, None);
        assert_eq!(parsed.findings[2].severity, ReviewSeverity::Nit);
    }

    #[test]
    fn parser_extracts_fenced_json_and_wrapper_object() {
        let fenced = "Here is my review:\n```json\n{\"findings\":[{\"severity\":\"Risk\",\"file\":\"src/x.rs\",\"line\":9,\"summary\":\"Missing timeout\",\"suggestion\":\"Set 30s timeout\"}]}\n```\nHope this helps.";
        let parsed = parse_review_response(fenced);
        assert!(!parsed.used_fallback);
        assert_eq!(parsed.findings.len(), 1);
        assert_eq!(parsed.findings[0].severity, ReviewSeverity::Risk);
        assert_eq!(parsed.findings[0].line, Some(9));
    }

    #[test]
    fn parser_handles_empty_array_and_empty_text() {
        assert_eq!(
            parse_review_response("[]"),
            ReviewResult {
                findings: Vec::new(),
                used_fallback: false,
            }
        );
        assert_eq!(
            parse_review_response("   "),
            ReviewResult {
                findings: Vec::new(),
                used_fallback: false,
            }
        );
    }

    #[test]
    fn parser_falls_back_gracefully_on_plain_prose() {
        let prose = "Overall looks good, though you might want to check error handling in main.rs.";
        let parsed = parse_review_response(prose);
        assert!(parsed.used_fallback);
        assert_eq!(parsed.findings.len(), 1);
        assert_eq!(parsed.findings[0].severity, ReviewSeverity::Nit);
        assert_eq!(parsed.findings[0].summary, prose);
    }

    #[test]
    fn parser_caps_very_long_prose_fallback() {
        let prose = "x".repeat(FALLBACK_MAX_CHARS + 100);
        let parsed = parse_review_response(&prose);
        assert!(parsed.used_fallback);
        assert_eq!(parsed.findings.len(), 1);
        assert!(parsed.findings[0].summary.chars().count() <= FALLBACK_MAX_CHARS);
        assert!(parsed.findings[0].summary.ends_with('…'));
    }
}
