# AI Code Review — Phased Design Plan

## Goals

Add lightweight, non-blocking AI code review inside FlintEdit by reusing the existing `flint_core::ai` three-protocol layer (`OpenAiCompatible`, `Anthropic`, `Gemini`), `flint_app::ai` HTTP/KeyVault runner, and `Settings -> AI` profile configuration.

AI review is strictly advisory: it **never hard-blocks Commit**.

## Phase 1 — Changes Panel Pre-Commit Review

### Scope & Entry Point
- Place a `Review` button next to `AI Generate` in the Commit panel (`crates/flint-app/src/workbench/changes.rs:2026-2090`).
- **Diff selection:**
  - If staged/checked files exist, review the staged diff.
  - Otherwise fall back to the unstaged diff (and disable the button with a tooltip when both are empty or no AI profile is configured).
- **Execution:** run on a background thread with `Cancel` support (same pattern as `cancel_ai_generate` in `changes.rs:2031-2040`), zero network activity until the user clicks `Review`.
- **Advisory guarantee:** Commit / Amend / Commit & Push remain enabled independently of review state or findings.

### Core Pipeline (`crates/flint-core/src/ai_review.rs`)
1. **Noise filtering (`prepare_review_diff`):** skip binary diffs (`Binary files`, `GIT binary patch`), lockfiles (`Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lockb`, `Gemfile.lock`, `composer.lock`, `poetry.lock`, `go.sum`, `flake.lock`, `uv.lock`, `Podfile.lock`), and minified/generated artifacts (`*.min.js`, `*.min.css`, `*.map`, `*.pb.go`, `*.g.dart`, `*.generated.*`, `*.snap`).
2. **Deterministic budget cap:** default `DEFAULT_REVIEW_MAX_CHARS = 24_000`; whole-file preservation first, line-level truncation only if the very first eligible file exceeds the budget. Exposes `truncated: bool`, `included_files`, `skipped_files`, `skipped_paths`, and `omitted_files`.
3. **Structured prompt (`build_review_prompt`):** requests a compact JSON array of findings (`severity`, `file`, `line`, `summary`, `suggestion`), honoring `AiSettings::commit_language` and `custom_instructions`.
4. **Resilient parser (`parse_review_response`):** accepts raw JSON arrays, `{"findings": [...]}`, markdown ```` ```json ```` fences, or prose-wrapped arrays; normalizes severities to `Bug` / `Risk` / `Nit` (sorted highest-severity first). If the model returns plain prose, falls back to a single informational `Nit` summary item (`used_fallback: true`) and never panics.

### UI Follow-Up Wiring Hooks (Not Included in Phase 1 Core Series)
- **Trigger & cancel bar:** `crates/flint-app/src/workbench/changes.rs:2026-2090` (alongside `ai-generate-button`, `ai-cancel-button`, and `ai-profile-picker`).
- **Click-to-jump:** emit `ChangesEvent::OpenDiff { path, staged, is_untracked }` (existing handler at `crates/flint-app/src/workbench/changes.rs:1728-1732`) and scroll/focus the target line when `finding.line` is `Some(line)`.
- **HTTP execution:** reuse `crates/flint-app/src/ai.rs` non-streaming/streaming chat runner with the active `AiProfile` and `KeyVault` secret lookup.
- **Modal/overlay presentation:** render findings inside the existing `dialog_shell::card` with semantic `Bug` (`danger`), `Risk` (`warning`), and `Nit` (`text_muted`) badges, plus a footer banner showing `skipped_files` / `omitted_files` when `truncated` is true.

## Phase 2 — Commit & Branch Compare Review
- **Git Graph commit review:** add right-click `Review Commit` action on commit rows in the history graph, feeding the commit diff into `prepare_review_diff`.
- **Three-dot branch compare review:** reuse `BranchCompareSummary` (`crates/flint-core/src/git/compare.rs`) to review PR/MR-style `merge-base` diffs before opening a pull request.
- **One-click Copy Summary:** format findings as a compact Markdown checklist (`- [Bug] path:line — summary`) for pasting into PR descriptions or review comments.
