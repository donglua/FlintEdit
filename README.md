# FlintEdit

macOS 优先、Linux 一等兼容的纯 Rust（GPUI）极速轻量文本 / 代码编辑器，内置一流 Git 工作台。Linux 兼容规划见 [docs/linux.md](docs/linux.md)。

- **编辑器优先**：EditPlus 级秒开体验，支持单文件、无标题草稿（Untitled Scratchpad）与普通非 Git 目录；无 Git 仓库时 Git 控件自动收起，不阻断编辑。
- **内置 Git 工作台**：Changes / Commit、Stash、Git Log、WorkingDiff / CommitDiff / Merge 与编辑器 Tab 共处同一条 TabBar。
- **CLI**：`flint` —— `flint <file>` 打开单个文件，`flint <dir>` 按目录打开工作区，`flint` 恢复上次窗口或新建空草稿。

## 来源

FlintEdit 源自用户自己的 [`donglua/JetGit`](https://github.com/donglua/JetGit) 深化而来：从 JetGit 迁移纯 Rust 底座（`crates/jetgit-core`、`crates/jetgit-app`、`scripts/bench_gpui.sh`），改名为 `flint-core` / `flint-app`；旧 Tauri 壳（`src/`、`src-tauri/`）留在 JetGit 归档，不迁入本仓。

规划与架构见 [docs/rfcs/001-bootstrap-and-ui-architecture.md](docs/rfcs/001-bootstrap-and-ui-architecture.md)（RFC-001，Accepted）。

## 性能门禁

继承 JetGit GPUI 壳实测门禁（基线见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)，**该基线为 JetGit 实测数据迁移而来，FlintEdit 的实测数据尚未在 Mac 上跑出**）：

| 指标 | 门禁 |
| :--- | :--- |
| 热启动 | ≤ 220 ms（JetGit 基线 206 ms） |
| 10 Tab 稳态内存 | ≤ 50 MB（JetGit 基线 41 MB） |
| Release `.dmg`（macOS） | ≤ 11 MiB（语法包后实测约 9.92 MiB；旧 < 8.5 MB 门禁已 superseded，见 RFC-001 附录 H） |
| Release `.tar.xz`（Linux） | ≤ 11 MiB（xz -6 实测约 10.3 MiB；2026-12-12 按平台重定，见 RFC-001 附录 H） |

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
│   ├── linux.md                     # Linux 兼容规划（Phase 1）
│   └── screenshots/               # 固定 Demo 仓库 5 张视觉对照基线（待补）
├── scripts/
│   ├── bench_gpui.sh              # 启动耗时、10 Tab 内存与 .dmg 包体门禁（--linux 改测 .tar.xz）
│   └── package_linux.sh           # Linux .tar.xz 打包（Phase 1 从 JetGit 适配，2026-12-12 改 xz）
├── packaging/
│   └── linux/
│       └── io.github.donglua.flintedit.desktop
└── crates/
    ├── flint-core/                # 迁自 jetgit-core：文本/编码/搜索/文件树 + Git 内核
    └── flint-app/                 # 迁自 jetgit-app：GPUI 壳（含 flint CLI 入口）
```

## 待验证清单（Linux 与 macOS 分开）

**以下各项均尚未验证**（本仓内容为从 GitHub 文本搬运与改名，未在 Mac 上构建或运行；Linux 构建也未在本机跑出，本机无 cargo 工具链）：

### Linux（有 Rust 工具链的 Linux 环境可验证）

- [ ] `cargo build -p flint-app --release` 通过；`flint` 可启动、打开文件 / 目录 / 空草稿
- [ ] `cargo test -p flint-core` 与 `cargo test -p flint-app` 全绿（含 Phase 1 的 WCAG AA 与原语单测）
- [ ] `./scripts/bench_gpui.sh --linux`：热启动 ≤ 220 ms、10 Tab 内存 ≤ 50 MB、`.tar.xz` ≤ 11 MiB
- [ ] `./scripts/package_linux.sh` 产出 `.tar.xz` ≤ 11 MiB；桌面入口三处 app_id 一致，任务栏显示 FlintEdit 图标
- [ ] 字体 / IME / xdg-desktop-portal / Vulkan / inotify / WM 快捷键验收（Wayland 与 X11 各一遍，清单见 [docs/linux.md](docs/linux.md) §6）

### macOS（实机验证）

- [ ] `cargo test` 全绿
- [ ] `flint` 可编译运行（`flint <file>` / `flint <dir>` / 空启动）
- [ ] 热启动 ≤ 220 ms、10 Tab 内存 ≤ 50 MB、Release `.dmg` ≤ 11 MiB（执行 `scripts/bench_gpui.sh` 实测回填）
- [ ] 实机探针：`appears_transparent` + 红绿灯定位 + 毛玻璃（`Blurred`）稳定性、`FlintIcons` 组合 `AssetSource` 与体积增量（< 100 KB）
- [ ] 5 张视觉对照基线（`docs/screenshots/`，JetGit 原仓的 `blame.png` / `workbench.png` 未迁移，待在 Mac 上另行处理）
- [ ] `ui_kit/theme.rs` 的 WCAG AA（≥ 4.5:1）`#[test]`（Phase 1 已把 `text_muted` 调到达标，单测待跑）

## 后续清理：FlintEdit 独立化（现在不删，只记清单）

FlintEdit 要独立：带日期的文档与 JetGit 来源说明以后可以删除，
JetGit 后续由用户自己删除，我方不删 `donglua/JetGit` 仓库；
FlintEdit 聚焦，不要让用户去翻其他仓库。

**触发条件（两个都满足才动手）：** FlintEdit 有了自己的实测基准数据
并回填 `docs/BENCHMARKS.md`；且用户已删除 JetGit 仓库。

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

**现状（2026-12-11 核查，提及 JetGit 的文件只有 5 个）：**
RFC 10 处、`docs/BENCHMARKS.md` 1 处（但全文数据与日期都是 JetGit
实测基线）、`NOTICE` 3 处、`rust-toolchain.toml` 2 处、`README.md` 9 处。

**现在不删的理由：** `BENCHMARKS` 的实测数据目前仍是 JetGit 基线，
FlintEdit 自己的实测尚未在 Mac/Linux 上跑出；删了来源说明会让
数据来源不明，也会丢掉 RFC 的架构决策记录。

## 许可证

FlintEdit 采用 **MIT OR Apache-2.0** 双许可，你可以任选其一使用本项目：

- [MIT License](LICENSE-MIT)
- [Apache License 2.0](LICENSE-APACHE)

除非你另行明确声明，你有意提交并纳入本项目的任何贡献，均按上述双许可授权，不附加额外条款。
