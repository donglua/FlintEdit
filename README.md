<p align="center">
  <img src="assets/icons/icon.svg" alt="FlintEdit icon" width="128" height="128">
</p>

<h1 align="center">FlintEdit</h1>

<p align="center">
  <strong>Read, edit, review, commit. Nothing else.</strong><br>
  A native editor for the AI era — pure Rust, ~12 MiB, with a Git workbench built in.
</p>

<p align="center">
  English | <a href="README.zh-CN.md">简体中文</a> ·
  <a href="https://github.com/donglua/FlintEdit/releases/latest">Download</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="docs/ROADMAP.md">Roadmap</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/main-light.png">
  <img alt="FlintEdit main window" src="docs/screenshots/main-dark.png">
</picture>

<p align="center">
  <strong>~12 MiB</strong> download &nbsp;·&nbsp; <strong>~150 ms</strong> warm startup &nbsp;·&nbsp; <strong>43–49 MB</strong> with 10 tabs &nbsp;·&nbsp; <strong>zero</strong> Electron, JVM, or web view
</p>

## Why FlintEdit

AI writes more of the code now. What remains on your side is reading it,
fixing it, reviewing the diff, and committing it. FlintEdit is built for
exactly that loop — and deliberately stops there. No run/debug tooling, no
plugin marketplace, no indexing daemon warming up in the background.

It is a single native binary written in pure Rust on GPUI (the GPU UI
framework from Zed), for macOS and Linux. It opens instantly, stays out of
the way, and treats Git as a first-class surface instead of an extension.

## Highlights

- **Git is the workbench, not a plugin** — Changes/Commit, stash, Git Log
  graph, blame gutter, merge resolver, and branch compare live in the same
  tab bar as your files. Check files to define the commit scope, roll back
  from the context menu, compare any two branches read-only (three-dot,
  merge-base semantics) without touching your working tree.
- **AI where it earns its place** — one click reviews your staged (or
  unstaged) diff and returns structured Bug / Risk / Nit findings that jump
  to the Diff; commit messages can be drafted the same way. Bring your own
  provider and key — stored locally, never in the way of committing.
- **EditPlus-grade instant** — single files, scratchpads, and plain
  non-Git directories open immediately; without a repository the Git
  controls fold away instead of blocking you. Sessions restore your
  windows, tabs, and file tree.
- **Keyboard-first** — command palette (`Cmd/Ctrl+Shift+P`, fuzzy search
  with pinyin initials), global search & replace modal
  (`Cmd/Ctrl+Shift+F`), multi-cursor (`Cmd/Ctrl+D`), built-in terminal
  (`Ctrl+\``) with search and clickable URLs.
- **Small on purpose** — package size, startup time, and memory are
  enforced gates (≤ 15 MiB, ≤ 220 ms, ≤ 50 MB), measured on a real Mac,
  not aspirations. See [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
- **Dark and light, both first-class** — themes follow the system, tuned
  toward WCAG AA; UI in English or Simplified Chinese, switchable live.

## Download

Grab the latest build from
[GitHub Releases](https://github.com/donglua/FlintEdit/releases/latest):
macOS arm64 `.dmg` or Linux x86_64 `.tar.xz`, both under 12 MiB.

The macOS app is ad-hoc signed and not notarized, so Gatekeeper will
block the first launch. Move `FlintEdit.app` to Applications, then either
right-click → Open, or clear the quarantine flag:

```sh
xattr -cr /Applications/FlintEdit.app
```

## What's inside

- **Editor** — Tree-sitter highlighting for 30+ languages (Rust,
  TypeScript/TSX, Python, Java, Kotlin, Swift, Go, C/C++, ArkTS/ETS,
  Markdown, and more, with sensible fallbacks), multi-cursor and column
  selection, Markdown source/split/preview, image and archive
  (`.jar`/`.apk`/`.aar`/`.zip`) tabs, atomic saves that preserve permissions.
- **Git** — stage/unstage, amend, commit & push with a pre-commit check
  line, stash, branch actions (checkout, rebase, merge, rename), Git Log
  with graph and commit detail, blame annotate gutter, side-by-side and
  unified Diff with horizontal scrolling, merge conflict resolver.
- **Terminal** — login shell in a bottom drawer, 10,000-line scrollback,
  in-terminal search, URL detection, theme following.
- **CLI** — `flint <file>` opens a file, `flint <dir>` opens a workspace,
  bare `flint` restores your previous windows.

## Build from source

```sh
cargo run -p flint-app -- .
```

Packaging scripts live in `scripts/` (`package_macos.sh`,
`package_linux.sh`); `scripts/bench_gpui.sh` checks the performance
gates. Architecture notes: [RFC-001](docs/rfcs/001-bootstrap-and-ui-architecture.md);
Linux specifics: [docs/linux.md](docs/linux.md).

## License

Dual-licensed under **MIT OR Apache-2.0** — use it under either:
[MIT](LICENSE-MIT) · [Apache 2.0](LICENSE-APACHE). Contributions are
accepted under the same dual license unless stated otherwise.
