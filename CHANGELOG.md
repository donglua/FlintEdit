# Changelog

## [Unreleased]

> v0.1.0 尚未发布。本文件只记录已落地的改动与待验证项；发布标签
> （`v0.1.0`）与 `.dmg` / `.tar.xz` 打包发布在 Mac / Linux 实机验证
> 通过后才打，不要提前打标签、不要谎称已发布。

### Added

- **双许可**：FlintEdit 采用 MIT OR Apache-2.0 双许可，新增
  `LICENSE-MIT` 与 `LICENSE-APACHE`，Cargo workspace 统一声明
  `license = "MIT OR Apache-2.0"`。
- **Phase 4 — Light 主题定稿**：表面与 VCS 色逐字取自 RFC-001 §4.2；
  正文色（`#1e2026`）、次要文字（`#575e68`）与 Diff/Merge 底色是
  Phase 4 的定稿选择，不再是占位。实算最小对比度：正文 13.52、
  次要文字 5.44，全部 ≥ WCAG AA 4.5:1。强调色 `#3574f0` 配白字仅
  4.28，加深为 `#2f66d0` 后白字 5.34。默认偏好仍是跟随系统
  （`ThemePreference::System`，用户决定），深浅两套按系统外观切换。
- **Phase 4 — 单层 TabBar**：Diff 不再是中心 Dock 组的独立面板，
  改做 `TabHost` 里的一个 Tab；中心组只剩 TabHost 一个面板，40px
  TabBar 是唯一 Tab 条（RFC §4.3 原意）。
- **Phase 4 — 脏标记形状化**：Tab 标题不再拼 `●`，按 `is_dirty` 在
  标题前画 8px 实心圆点；全仓功能性 Unicode 替身图标清零。
- **Phase 4 — NavRail 图标化**：轨上画 `FlintIcons` 图标 + 快捷键小字，
  不再画中文标签（Files `Folder`、Changes `GitBranch`、Stash `Clock`、
  Git Log `History`、Settings `Settings`，不新增图标，仍为 47 个）。
- **Phase 4 — 窗口失焦态弱化**：失焦时激活 Tab / Diff 芯片文字、
  NavRail 激活项、状态栏分支徽标退为次要文字色；失败入口保持危险色。
- **Phase 4 — Settings 面板**：最初落为左栏 Dock 面板（后改为模态窗，见
  Changed），主题偏好（跟随系统 / 深色 / 浅色）、界面字号（11–18px）、
  编辑器字号（11–20px），持久化为 `app_data_dir()/settings.json`，
  改动即保存、即生效。
- **Phase 4 — 毛玻璃决策**：默认不开。Phase 0 的 macOS 实机探针从未
  跑过，无探针数据，不编造结论；探针通过后由后续 RFC 附录更新决策。
- 图标 SVG 入仓：`assets/icons/icon.svg`、
  `packaging/linux/hicolor/scalable/apps/flintedit.svg`
  （用户定稿的三片火花矢量版）。

### Changed
- **包体门禁按平台重定（2026-12-12）**：macOS `.dmg` ≤ 11 MiB，
  Linux 打包改 `.tar.xz`（xz -6）且 ≤ 11 MiB；双平台 < 8.5 MB
  是语法包之前的基线、两平台都已超，superseded（RFC-001 附录 H）。

- **Settings 改为模态窗**：设置从左栏 Dock 面板移出，不再占面板位置；
  NavRail 底部 Settings 图标（`⌘,`）与菜单“设置…”改为打开模态窗
  （`OverlayCard` + 全屏遮罩，Esc / 回车 / 关闭按钮 / 点击遮罩关闭，
  焦点往返；打开时编辑器不可交互）。内容与持久化不变（主题偏好 /
  界面字号 / 编辑器字号，`settings.json`）。附带补上 Phase 4 漏掉的
  `impl EventEmitter<SettingsEvent>`（见 RFC 附录 E）。
- **Phase 3 — 核心视图精修与虚拟化**：FileTree 换 `uniform_list`
  虚拟滚动；EditableDiff 精修（真实 hunk 范围、45° 斜线 Filler、
  图标栏、圆角 checkbox）；Changes 面板图标化（FlintIcons 44→47）；
  BranchPopover 接 OverlayCard（阴影 + 焦点恢复）；非 Git 下左 Dock
  按模式重建（彻底移出 Changes Tab）；README 修正（RFC-001 从独立
  清理清单拿掉，留作历史记录）。
- **Phase 2 — 壳层重构与无 Git 模式**：`workbench/` / `views/` 只经
  `ui_kit` 用 `gpui_kit`；overlay 接 `BoxShadow` 与系统外观订阅接线；
  NavRail（Files ⌘1 / Changes ⌘0 / Stash ⌘2，底部 Git Log ⌘9 /
  Settings ⌘,）+ 统一 40px TabBar；非 Git 模式（单文件、untitled
  草稿、普通目录）。
- **Phase 1 — Design System 底座**：`theme.rs` 重写（4 级 Dark 层级、
  半透明边框、VCS 色、双轨同步）、`FlintIcons`（44 个 Lucide 图标）、
  6 个 `ui_kit` 原语；app_id 定为 `io.github.donglua.flintedit`；
  Linux 一等兼容规划（`docs/linux.md`、`package_linux.sh`、桌面文件、
  `bench_gpui.sh --linux`）。
- **Phase 0 — 建仓迁移**：从用户自有仓库 JetGit 迁移纯 Rust 底座
  （`flint-core` / `flint-app`），66 个文件；旧 Tauri 壳留在 JetGit
  归档，不迁移。

### Fixed

- **Linux 编译修复（用户实机 patch，8 个文件）**：`theme.rs` 删掉重复
  粘贴的残行（语法错误）；图标改名 `History`→`ClockArrowUp`、
  `Trash2`→`Trash`、`Filter`→`Funnel`（与 gpui-kit 内置 Lucide 集对齐，
  图标总数仍为 47）；`div().id(...)` 的函数返回类型改为 `Stateful<Div>`；
  `window.is_focused()`（不存在）改为 `window.is_window_active()`；
  补上 Phase 4 漏掉的 `impl EventEmitter<SettingsEvent>`。

### Known gaps — 待实机验证（未验证，不谎称通过）

- 本机无 cargo/rustc：`cargo test`、编译、性能门禁（热启动 ≤220ms、
  10 Tab 内存 ≤50MB、`.dmg` / `.tar.xz` ≤11MiB）、中英文 IME 人工验收、
  5 张视觉基线全部待 Mac / Linux 实机验证。
- 用户 Linux 实机截图（2026-12-11，`/home/user/1765000/demo-repo`）
  已证明应用能在 Linux 上跑起来（开仓、变更面板、分支与同步控件
  均正常），但性能数字没有，不编造。
- 拓扑图与合并解决器仍是中心组 Dock 面板，打开时分组条会再次出现。
- `assets/icons/128x128.png` 与其余图标二进制（1024 PNG、macOS
  `.icns` + iconset、Linux hicolor 各尺寸 PNG）因推送流程只支持
  UTF-8 文本、尚未入仓，须用户在 Mac 上用 git 推一次原子提交补齐。
- CI 迁移方案待决策（三选一，见 `docs/linux.md` §7）：glibc 2.35
  容器内构建 / 改 ubuntu-24.04 / musl 静态构建；ubuntu-22.04 将于
  2027-04-17 完全停止支持。
- 截图 PNG（`docs/screenshots/`）尚未入仓，另行处理。
