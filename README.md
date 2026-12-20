<p align="center">
  <img src="assets/icons/icon.svg" alt="FlintEdit icon" width="128" height="128">
</p>

<h1 align="center">FlintEdit</h1>

<p align="center">
  English | <a href="README.zh-CN.md">简体中文</a>
</p>

A fast, lightweight pure-Rust (GPUI) text / code editor, macOS-first with first-class Linux support and a built-in Git workbench. See [docs/linux.md](docs/linux.md) for the Linux compatibility plan.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/main-light.png">
  <img alt="FlintEdit main window" src="docs/screenshots/main-dark.png">
</picture>

- **Editor first**: EditPlus-grade instant startup; single files, untitled scratchpads, and plain non-Git directories all work. Without a Git repository the Git controls fold away instead of blocking editing.
- **Command palette and multi-cursor**: `Cmd/Ctrl+Shift+P` fuzzy-searches 64 commands (pinyin initials, recently used pinned first, Git commands greyed out without a repository); `Cmd/Ctrl+D` adds the next occurrence of the selected word, plus `Alt+Click` cursors and column selection.
- **Global search and replace**: `Cmd/Ctrl+Shift+F` opens a centered modal (grouped results, match highlighting, context preview, regex / whole word / glob, query history); the replace tab previews per-match checkboxes before writing back. In-file find is `Cmd/Ctrl+F`, replace `Cmd/Ctrl+Alt+F`.
- **Built-in terminal**: `Ctrl+\`` toggles a bottom-drawer single-session terminal — login shell, 10,000-line scrollback, in-terminal search (`Cmd/Ctrl+F`), URL detection (`Cmd/Ctrl+click` to open), double-click word / triple-click line / select-all, context-menu copy & paste, theme following. Multiple tabs and IME composition are later milestones.
- **Event notifications**: operation results appear as stacked cards in the bottom-right corner (up to 3, merged counts, hover to pause, errors never auto-dismiss); the status bar keeps only persistent state.
- **Built-in Git workbench**: Changes / Commit, Stash, Git Log (bottom drawer), and WorkingDiff / CommitDiff / Merge tabs share one tab bar with editor tabs. The Blame gutter on the left (author · relative time, grouped by commit and colored by age, scroll-synced with the editor) jumps to the corresponding commit on click. In the Commit panel, checked files are the commit scope and the Diff follows the selected file; Amend / All (`-a`) and Commit / Commit & Push sit on the same bottom row with a pre-commit check line. Right-click a file / directory for `Rollback…` (or use the inline rollback button) to revert after confirmation: staged changes restore to HEAD, unstaged changes drop the working tree only, untracked files are deleted.
- **Branch compare and AI Review**: a read-only three-dot branch compare dialog (merge-base semantics, ahead/behind counts, file list with A/M/D/R badges, click a file to open its read-only Diff; never checks out or touches the working tree). The Changes panel has an AI Review button that reviews staged changes first and falls back to unstaged, reports structured Bug / Risk / Nit findings that jump to the Diff on click, and can copy a Markdown summary; it never blocks committing.
- **UI language**: English (default) / Simplified Chinese, switchable in Settings with immediate effect, persisted as the `language` field (`en` / `zh-CN`) in `settings.json`; covers native menus, the NavRail, panel titles, main dialogs, the status bar, and empty states.
- **Multiple windows and session restore**: `Ctrl+N` (`Cmd+N` on macOS, implemented in code, pending real-Mac verification) or the File menu opens a new empty window; reopening the same repository only activates its existing window. Quitting saves all repository windows; closing a window individually removes that repository from the restore list. Launching without arguments restores the previous repository windows (geometry, tabs, expanded file-tree directories, left panel), falling back to the current directory when there is nothing to restore.
- **CLI**: `flint` — `flint <file>` opens a single file, `flint <dir>` opens a directory as a workspace, and bare `flint` restores the previous repository windows, or opens the current directory when there is nothing to restore (with an empty scratchpad if it is not a repository).
- **Syntax highlighting** (Tree-sitter): Rust, TypeScript/TSX, JavaScript/JSX, Python, Java, Kotlin, Swift, Go, C/C++, HTML, CSS, JSON, TOML, YAML, Shell (bash/zsh), Markdown, Proto, CMake, Make, Lua, GraphQL, Astro, Svelte, EJS, ERB, Zig, Diff/Patch; ArkTS/ETS (`.ets` / `.arkts`) highlight as TypeScript and JSONC as JavaScript. Languages without a dedicated grammar fall back: XML/SVG/PHP/Vue as HTML, Groovy/Gradle/Dart/C#/Scala as Java, Ruby as Python, INI/Conf/Properties as TOML. Languages with oversized grammar tables, such as SQL and Elixir, are plain text.

## Planning and architecture

Planning and architecture live in [docs/rfcs/001-bootstrap-and-ui-architecture.md](docs/rfcs/001-bootstrap-and-ui-architecture.md) (RFC-001, Accepted); the version roadmap is in [docs/ROADMAP.md](docs/ROADMAP.md).

## Performance gates

Gates and measurements (details in [docs/BENCHMARKS.md](docs/BENCHMARKS.md); includes a Linux no-GPU VM set and a 2026-12-15 real-Mac set):

| Metric | Gate | FlintEdit measured |
| :--- | :--- | :--- |
| Warm startup | ≤ 220 ms | **151 / 154 / 160 ms** (real Mac, 2026-12-15) ✅; Linux no-GPU VM reference 115 ms |
| 10-tab steady memory | ≤ 50 MB | **43–49 MB** `phys_footprint` (real Mac, lazy 43 / 48 / 48 MB, eager 49 MB, 2026-12-15) ✅; Linux no-GPU VM 132 MB PSS (includes ~40 MB of software rendering stack, not comparable) |
| Release `.dmg` (macOS) | ≤ 15 MiB | **11.09 MiB** (packaged on a real Mac, 2026-12-15, signature verified) ✅ |
| Release `.tar.xz` (Linux) | ≤ 15 MiB | **11.86 MiB** (v0.3.0 build, 2026-12-16) ✅; v0.2.0 was 10.99 MiB (xz -9e, 2026-12-14) |

Gate script: `scripts/bench_gpui.sh` (startup time, 10-tab memory, and `.dmg` size; the `--linux` variant measures the `.tar.xz` size gate instead).

## Workspace layout

```text
FlintEdit/
├── Cargo.toml                     # Workspace root (pure Rust)
├── README.md
├── README.zh-CN.md                # Simplified Chinese README
├── NOTICE                         # Third-party open-source attribution
├── docs/
│   ├── rfcs/
│   │   └── 001-bootstrap-and-ui-architecture.md
│   ├── BENCHMARKS.md
│   ├── ROADMAP.md                 # Version roadmap (v0.3 terminal, etc.)
│   ├── FEATURE_AUDIT.md           # Feature-parity audit and fix batches
│   └── linux.md                   # Linux compatibility plan (Phase 1)
├── scripts/
│   ├── bench_gpui.sh              # Startup / 10-tab memory / .dmg size gates (--linux: .tar.xz)
│   ├── package_linux.sh           # Linux .tar.xz packaging (xz)
│   └── package_macos.sh           # macOS .app assembly + .dmg packaging (run with bash, see below)
├── assets/
│   └── icons/                     # App icon SVG and PNGs (128 / 1024)
├── packaging/
│   ├── macos/                     # Info.plist + FlintEdit.icns + iconset
│   └── linux/
│       ├── io.github.donglua.flintedit.desktop
│       └── hicolor/               # Linux icons at all sizes
└── crates/
    ├── flint-core/                # Text/encoding/search/file tree + Git core
    └── flint-app/                 # GPUI shell (includes the flint CLI entry)
```

## Verification status (Linux and macOS separately)

Per-item verdicts for the feature-parity audit and fix batches 1–4 are in [docs/FEATURE_AUDIT.md](docs/FEATURE_AUDIT.md).
**v0.3.0** (2026-12-17): command palette, multi-cursor, built-in terminal,
event-notification cards, global search modal and replace, redesigned
Commit panel, left-sidebar toggle position fix, and code-review fixes;
Linux package 11.86 MiB, 905 workspace tests passing, real-Mac acceptance
(look and feel, IME, terminal Chinese input) passed. The macOS arm64
`.dmg` and Linux x86_64 `.tar.xz` are on GitHub Releases. Details in
`CHANGELOG.md` and [docs/ROADMAP.md](docs/ROADMAP.md).
**v0.2.0** (2026-12-15). Performance gates re-measured on a real Mac on
2026-12-15: warm startup 151 / 154 / 160 ms, 10-tab steady memory
43–49 MB, `.dmg` 11.09 MiB, all within gate. The `.app` in the macOS
`.dmg` is ad-hoc signed and not notarized, so Gatekeeper blocks the
first launch as "unidentified developer": move `FlintEdit.app` into
Applications and right-click → Open, or run
`xattr -dr com.apple.quarantine /Applications/FlintEdit.app` first.
The macOS immersive header, menus, motion, and overall look still await
manual real-device acceptance.

### Linux (verified / unverified)

- [x] `cargo build -p flint-app` passes; `flint` launches and opens files / directories / empty scratchpads (Xvfb + Mesa lavapipe software-rendering GUI screenshot verification, including `Ctrl+N` new empty window and no-argument fallback to the current directory)
- [x] `cargo test -p flint-core` (307 passed) and `cargo test -p flint-app` (479 passed, including WCAG AA and primitive unit tests; one symbol-index timing assertion flakes under heavy load and passes when run alone)
- [x] Markdown Source / Split / Preview modes (segmented control and `Ctrl+Shift+V` switching, live Split refresh, dark/light screenshot verification); local images really load, remote images are placeholders only, preview links are clickable (local documents open in a new tab at the anchor heading, external links go to the system default handler); not full CommonMark
- [x] Archive tab: `.jar` / `.apk` / `.zip` summary card + entry list + text-entry preview (JAR manifest attributes; APK package name/version/SDK/permissions/components/dex classes/native libraries; dark/light screenshot verification; macOS unverified)
- [x] Image tab: PNG / JPEG / GIF / WebP / SVG preview (fit / actual size / stepped zoom, checkerboard transparency, format-and-size info bar, dark/light screenshot verification); binary info cards and Diff image/info comparison landed (GUI and macOS unverified)
- [x] `./scripts/package_linux.sh` produces a 10.99 MiB `.tar.xz` ≤ 15 MiB with complete contents; the desktop entry app_id matches in all three places (`io.github.donglua.flintedit`)
- [x] Warm startup 115 ms (no-GPU VM reference) ≤ 220 ms
- [ ] 10-tab memory ≤ 50 MB: VM measured 132 MB PSS, **not passing**; retest on a real-GPU machine pending
- [ ] Full GUI loop of two repository windows → quit → no-argument restart restore (close/quit restore list, expanded directories, and left panel have unit tests; `Ctrl+N` and quit-time persistence are GUI-verified)
- [ ] Font / IME / xdg-desktop-portal / Vulkan / inotify / WM shortcut acceptance (one pass each on Wayland and X11; checklist in [docs/linux.md](docs/linux.md) §6)
- [ ] Taskbar icon display on real Wayland / X11 desktops

### macOS (all pending real-device verification)

- [ ] `cargo test` all green; `flint` compiles and runs (`flint <file>` / `flint <dir>` / no-argument window restore)
- [ ] `Cmd+N` new window and File menu "New Window" (implemented in code, not yet verified on a Mac)
- [x] Warm startup ≤ 220 ms, 10-tab memory ≤ 50 MB, Release `.dmg` ≤ 15 MiB (real Mac, 2026-12-15: 151 / 154 / 160 ms, 43–49 MB, 11.09 MiB, all passing; the packaging script has run on a real Mac with a valid signature)
- macOS packaging: `bash scripts/package_macos.sh` (repository snapshot pushes do not preserve script executable bits, so always run it with `bash`) assembles `FlintEdit.app` and produces `release-assets/FlintEdit-<ver>-macos-<arch>.dmg`, judged against the ≤ 15 MiB gate; the `.app` is ad-hoc signed and verified, not notarized
- [ ] Real-device probes: Overlay Titlebar (`appears_transparent` + traffic-light positioning) and frosted glass (`Blurred`) stability; frosted glass is off by default
- [ ] Chinese/English IME manual acceptance
- [ ] 5 visual comparison baselines (`docs/screenshots/` not yet in the repository, to be handled on a Mac)

## License

FlintEdit is dual-licensed under **MIT OR Apache-2.0**; use it under either license:

- [MIT License](LICENSE-MIT)
- [Apache License 2.0](LICENSE-APACHE)

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this project is licensed under the same dual license, without additional terms.
