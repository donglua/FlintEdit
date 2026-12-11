# FlintEdit

macOS 原生纯 Rust（GPUI）极速轻量文本 / 代码编辑器，内置一流 Git 工作台。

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
| Release `.dmg` | < 8.5 MB（JetGit 基线 7.9 MB） |

门禁脚本：`scripts/bench_gpui.sh`（启动耗时、10 Tab 内存与 `.dmg` 包体）。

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
│   └── screenshots/               # 固定 Demo 仓库 5 张视觉对照基线（待补）
├── scripts/
│   └── bench_gpui.sh              # 启动耗时、10 Tab 内存与 .dmg 包体门禁
└── crates/
    ├── flint-core/                # 迁自 jetgit-core：文本/编码/搜索/文件树 + Git 内核
    └── flint-app/                 # 迁自 jetgit-app：GPUI 壳（含 flint CLI 入口）
```

## Phase 0 状态与 Mac 待验证清单

**以下各项均尚未验证**（本仓内容为从 GitHub 文本搬运与改名，未在 Mac 上构建或运行）：

- [ ] `cargo test` 全绿
- [ ] `flint` 可编译运行（`flint <file>` / `flint <dir>` / 空启动）
- [ ] 热启动 ≤ 220 ms、10 Tab 内存 ≤ 50 MB、Release `.dmg` < 8.5 MB（执行 `scripts/bench_gpui.sh` 实测回填）
- [ ] 实机探针：`appears_transparent` + 红绿灯定位 + 毛玻璃（`Blurred`）稳定性、`FlintIcons` 组合 `AssetSource` 与体积增量
- [ ] 5 张视觉对照基线（`docs/screenshots/`，JetGit 原仓的 `blame.png` / `workbench.png` 未迁移，待在 Mac 上另行处理）
- [ ] `ui_kit/theme.rs` 的 WCAG AA（≥ 4.5:1）`#[test]`

## 许可证

**源仓无 LICENSE，新仓 LICENSE 待用户决定。**JetGit 仓库中不存在 `LICENSE`（亦无 `LICENSE.md`），本次迁移未编造任何许可证全文，未写入 `LICENSE` 文件。
