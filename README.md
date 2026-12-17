# FlintEdit

macOS 优先、Linux 一等兼容的纯 Rust（GPUI）极速轻量文本 / 代码编辑器，内置一流 Git 工作台。Linux 兼容规划见 [docs/linux.md](docs/linux.md)。

- **编辑器优先**：EditPlus 级秒开体验，支持单文件、无标题草稿（Untitled Scratchpad）与普通非 Git 目录；无 Git 仓库时 Git 控件自动收起，不阻断编辑。
- **命令面板与多光标**：`Cmd/Ctrl+Shift+P` 模糊检索 64 条命令（拼音首字母、最近使用置顶、无仓库时 Git 命令置灰）；`Cmd/Ctrl+D` 逐个添加相同词选区，另支持 `Alt+Click` 添加光标与列选区。
- **全局搜索与替换**：`Cmd/Ctrl+Shift+F` 居中模态框（分组结果、匹配高亮、上下文预览、正则 / 全词 / glob、查询历史），替换页签逐条勾选预览后写回；文件内查找 `Cmd/Ctrl+F`、替换 `Cmd/Ctrl+Alt+F`。
- **内置终端**：`Ctrl+\`` 底部抽屉单会话终端，登录 shell、10000 行 scrollback、终端内搜索（Cmd/Ctrl+F）、URL 识别（Cmd/Ctrl+点击打开）、双击选词/三击选行/全选与右键复制粘贴、主题跟随；多页签与 IME 组合输入为后续里程碑。
- **事件通知**：操作结果以右下角浮层卡片呈现（最多 3 张堆叠、合并计数、悬停暂停、Error 不自动消失），状态栏只保留常驻状态。
- **内置 Git 工作台**：Changes / Commit、Stash、Git Log（底部抽屉）、WorkingDiff / CommitDiff / Merge 与编辑器 Tab 共处同一条 TabBar；Blame 行侧注释可点击跳转到对应提交。Commit 面板文件勾选即提交范围、Diff 跟随选中文件，Amend / 全部（-a）与 Commit / Commit & Push 同处底行，带提交前检查行。
- **界面语言**：English（默认）/ 简体中文，在设置中切换、即时生效并持久化到 `settings.json` 的 `language` 字段（`en` / `zh-CN`）；覆盖原生菜单、NavRail、面板标题、主要弹窗、状态栏与空状态。
- **多窗口与会话恢复**：`Ctrl+N`（macOS `Cmd+N`，代码分支已实现、待 Mac 实机验证）或文件菜单新建空窗口；同一仓库重复打开只激活已有窗口。退出时保存全部仓库窗口，单独关窗则把该仓库移出恢复列表；无参数启动恢复上次的仓库窗口（几何、Tab、文件树展开目录与左栏面板），无可恢复窗口时回退到当前目录。
- **CLI**：`flint` —— `flint <file>` 打开单个文件，`flint <dir>` 按目录打开工作区，`flint`（无参数）恢复上次仓库窗口，无可恢复窗口时在当前目录打开（非仓库则带空草稿）。
- **语法高亮**（Tree-sitter）：Rust、TypeScript/TSX、JavaScript/JSX、Python、Java、Kotlin、Swift、Go、C/C++、HTML、CSS、JSON、TOML、YAML、Shell（bash/zsh）、Markdown、Proto、CMake、Make、Lua、GraphQL、Astro、Svelte、EJS、ERB、Zig、Diff/Patch；ArkTS/ETS（`.ets` / `.arkts`）按 TypeScript、JSONC 按 JavaScript 上色。无专用 grammar 的语言降级映射：XML/SVG/PHP/Vue 按 HTML、Groovy/Gradle/Dart/C#/Scala 按 Java、Ruby 按 Python、INI/Conf/Properties 按 TOML 上色。SQL、Elixir 等 grammar 表过大的语言为纯文本。

## 来源

FlintEdit 源自 [`donglua/JetGit`](https://github.com/donglua/JetGit) 深化而来：从 JetGit 迁移纯 Rust 底座（`crates/jetgit-core`、`crates/jetgit-app`、`scripts/bench_gpui.sh`），改名为 `flint-core` / `flint-app`；旧 Tauri 壳（`src/`、`src-tauri/`）留在 JetGit 归档，不迁入本仓。

规划与架构见 [docs/rfcs/001-bootstrap-and-ui-architecture.md](docs/rfcs/001-bootstrap-and-ui-architecture.md)（RFC-001，Accepted）；版本路线图见 [docs/ROADMAP.md](docs/ROADMAP.md)。

## 性能门禁

门禁与实测（明细见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)；JetGit 基线为迁移来的历史数据，FlintEdit 自己的实测含 Linux 无 GPU VM 一组与 2026-12-15 macOS 真机一组）：

| 指标 | 门禁 | FlintEdit 实测 |
| :--- | :--- | :--- |
| 热启动 | ≤ 220 ms | **151 / 154 / 160 ms**（macOS 真机，2026-12-15）✅；Linux 无 GPU VM 参考值 115 ms |
| 10 Tab 稳态内存 | ≤ 50 MB | **43–49 MB** `phys_footprint`（macOS 真机，惰性 43 / 48 / 48 MB、eager 49 MB，2026-12-15）✅；Linux 无 GPU VM 为 132 MB PSS（含约 40 MB 软件渲染栈，不可互比） |
| Release `.dmg`（macOS） | ≤ 15 MiB | **11.09 MiB**（macOS 真机打包实测，2026-12-15，签名校验有效）✅ |
| Release `.tar.xz`（Linux） | ≤ 15 MiB | **11.86 MiB**（v0.3.0 构建实测，2026-12-16）✅；v0.2.0 为 10.99 MiB（xz -9e 实测，2026-12-14） |

门禁脚本：`scripts/bench_gpui.sh`（启动耗时、10 Tab 内存与 `.dmg` 包体；`--linux` 变体改测 `.tar.xz` 体积门禁）。

## Workspace 结构

```text
FlintEdit/
├── Cargo.toml                     # Workspace 根配置（纯 Rust）
├── README.md
├── NOTICE                         # 外部开源工艺归属声明
├── docs/
│   ├── rfcs/
│   │   └── 001-bootstrap-and-ui-architecture.md
│   ├── BENCHMARKS.md
│   ├── ROADMAP.md                 # 版本规划（v0.3 内置终端等）
│   ├── FEATURE_AUDIT.md           # 功能对齐审计与修复批次进度
│   └── linux.md                   # Linux 兼容规划（Phase 1）
├── scripts/
│   ├── bench_gpui.sh              # 启动耗时、10 Tab 内存与 .dmg 包体门禁（--linux 改测 .tar.xz）
│   ├── package_linux.sh           # Linux .tar.xz 打包（Phase 1 从 JetGit 适配，2026-12-12 改 xz）
│   └── package_macos.sh           # macOS .app 组装 + .dmg 打包（bash 运行，见下）
├── assets/
│   └── icons/                     # 应用图标 SVG 与 PNG（128 / 1024）
├── packaging/
│   ├── macos/                     # Info.plist + FlintEdit.icns + iconset
│   └── linux/
│       ├── io.github.donglua.flintedit.desktop
│       └── hicolor/               # Linux 各尺寸图标
└── crates/
    ├── flint-core/                # 迁自 jetgit-core：文本/编码/搜索/文件树 + Git 内核
    └── flint-app/                 # 迁自 jetgit-app：GPUI 壳（含 flint CLI 入口）
```

## 验证状态（Linux 与 macOS 分开）

功能对齐审计与修复批次 1–4 的逐项判定见 [docs/FEATURE_AUDIT.md](docs/FEATURE_AUDIT.md)。
**v0.3.0**（2026-12-17）：命令面板、多光标、内置终端、
事件通知浮层、全局搜索模态框与替换、Commit 面板重新
设计、左侧栏开关位置修正与代码评审修复；Linux 包
11.86 MiB、全仓测试 905 项通过，macOS 实机验收（观感、
IME、终端中文输入）已通过。macOS arm64 `.dmg` 与
Linux x86_64 `.tar.xz` 见 GitHub Releases。明细见
`CHANGELOG.md` 与 [docs/ROADMAP.md](docs/ROADMAP.md)。
**v0.2.0**（2026-12-15）。性能门禁
2026-12-15 macOS 真机复测：热启动 151 / 154 / 160 ms、
10 Tab 稳态 43–49 MB、`.dmg` 11.09 MiB，均通过门禁；macOS `.dmg` 内 `.app` 为
ad-hoc 签名、未公证，首次打开会被 Gatekeeper 按「无法验证
开发者」拦截，将 `FlintEdit.app` 移入「应用程序」后右键
「打开」放行，或执行
`xattr -dr com.apple.quarantine /Applications/FlintEdit.app` 再打开；
macOS 沉浸头部、菜单、动效与整体观感待人工实机验收。

### Linux（已验证 / 未验证）

- [x] `cargo build -p flint-app` 通过；`flint` 可启动、打开文件 / 目录 / 空草稿（Xvfb + Mesa lavapipe 软件渲染 GUI 截图验证，含 `Ctrl+N` 新建空窗口、无参数启动回退当前目录）
- [x] `cargo test -p flint-core`（307 passed）与 `cargo test -p flint-app`（479 passed，含 WCAG AA 与原语单测；另有 1 个符号索引计时断言高负载下抖动，单跑通过）
- [x] Markdown Source / Split / Preview 三模式（分段控件与 `Ctrl+Shift+V` 切换、Split 实时刷新，深浅主题截图验证）；本地图片真加载、远程图片不加载只占位、预览链接可点击（本地文档新 Tab 打开并定位锚点标题，外部链接交系统默认程序）、非完整 CommonMark
- [x] 归档 Tab：`.jar` / `.apk` / `.zip` 摘要卡 + 条目列表 + 文本条目预览（JAR 清单属性、APK 包名/版本/SDK/权限/组件/dex 类/native 库，深浅主题截图验证；macOS 未验证）
- [x] 图片 Tab：PNG / JPEG / GIF / WebP / SVG 打开预览（适配 / 实际大小 / 步进缩放、棋盘格透明底、格式尺寸信息栏，深浅主题截图验证）；二进制信息卡与 Diff 图片/信息对比已落地（GUI 与 macOS 未验证）
- [x] `./scripts/package_linux.sh` 产出 `.tar.xz` 10.99 MiB ≤ 15 MiB，包内容完整；桌面入口三处 app_id 一致（`io.github.donglua.flintedit`）
- [x] 热启动 115 ms（无 GPU VM 参考值）≤ 220 ms
- [ ] 10 Tab 内存 ≤ 50 MB：VM 实测 132 MB PSS **未通过**，真 GPU 机器待复测
- [ ] 两个仓库窗口退出 → 无参数重启恢复的完整 GUI 循环复验（关窗/退出恢复列表、展开目录与左栏面板已有单测，`Ctrl+N` 与退出落盘已 GUI 验证）
- [ ] 字体 / IME / xdg-desktop-portal / Vulkan / inotify / WM 快捷键验收（Wayland 与 X11 各一遍，清单见 [docs/linux.md](docs/linux.md) §6）
- [ ] 任务栏图标实机显示（Wayland / X11 桌面环境）

### macOS（全部待实机验证）

- [ ] `cargo test` 全绿、`flint` 可编译运行（`flint <file>` / `flint <dir>` / 无参数恢复窗口）
- [ ] `Cmd+N` 新建窗口与文件菜单「新建窗口」（代码分支已实现，未在 Mac 上验证）
- [x] 热启动 ≤ 220 ms、10 Tab 内存 ≤ 50 MB、Release `.dmg` ≤ 15 MiB（2026-12-15 Mac 真机实测：151 / 154 / 160 ms、43–49 MB、11.09 MiB，均通过；打包脚本已在 Mac 实机运行，签名校验有效）
- macOS 打包：`bash scripts/package_macos.sh`（仓库快照推送不保留脚本可执行位，统一用 `bash` 运行）组装 `FlintEdit.app` 并产出 `release-assets/FlintEdit-<ver>-macos-<arch>.dmg`，脚本按 ≤ 15 MiB 门禁判定；`.app` 经 ad-hoc 签名封口并校验、未公证
- [ ] 实机探针：Overlay Titlebar（`appears_transparent` + 红绿灯定位）与毛玻璃（`Blurred`）稳定性；毛玻璃默认不开
- [ ] 中英文 IME 人工验收
- [ ] 5 张视觉对照基线（`docs/screenshots/` 尚未入仓，待在 Mac 上处理）

## 后续清理：FlintEdit 独立化（现在不删，只记清单）

FlintEdit 独立维护：带日期的文档与 JetGit 来源说明在触发条件满足后
删除；`donglua/JetGit` 仓库的删除不在本仓范围内；本仓文档自包含，
不依赖其他仓库。

**触发条件（两个都满足才动手）：** FlintEdit 有了自己的实测基准数据
并回填 `docs/BENCHMARKS.md`；且 JetGit 仓库已删除。

**到时可删除 / 改写的项（只动文档与链接，不动代码逻辑与测试）：**

- `docs/BENCHMARKS.md` 开头的 JetGit 来源说明与旧测量日期
  （2026-12-09 / 2026-12-10 的 JetGit 实测基线数据）；
- `README.md`、`NOTICE`、`rust-toolchain.toml` 里的 JetGit 链接与
  溯源表述；
- FlintEdit 空间（web artifact）里链向 JetGit 的链接。

**不在清理范围：** `docs/rfcs/001-bootstrap-and-ui-architecture.md`。
RFC 是决策记录，留作历史，只改状态（Accepted / Superseded / Obsolete），
不改写原文、不删除文件；其中的创建日期与 JetGit 溯源表述是决策上下文，
随 RFC 一起保留。

**现状（2026-12-12 核查）：** 提及 JetGit 的文件仍为上述范围
（RFC、`docs/BENCHMARKS.md`、`NOTICE`、`rust-toolchain.toml`、
`README.md`，另有 `docs/FEATURE_AUDIT.md` 以 JetGit 功能宣称为
审计基准）。`BENCHMARKS` 已写入 FlintEdit 自己的 Linux 实测
（第十一节），但前十节仍是 JetGit 基线数据与日期。

**现在不删的理由：** 触发条件只满足一半——FlintEdit 已有 Linux
实测，但 Mac 实测未跑出、JetGit 仓库未删除；此时删来源说明会让
基线数据来源不明。

## 许可证

FlintEdit 采用 **MIT OR Apache-2.0** 双许可，你可以任选其一使用本项目：

- [MIT License](LICENSE-MIT)
- [Apache License 2.0](LICENSE-APACHE)

除非你另行明确声明，你有意提交并纳入本项目的任何贡献，均按上述双许可授权，不附加额外条款。
