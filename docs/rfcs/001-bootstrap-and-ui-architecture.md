# RFC-001：FlintEdit 新仓初始化、架构与 UI 体系规划

| 字段 | 内容 |
| :--- | :--- |
| **项目名称** | **FlintEdit**（仓库：`donglua/FlintEdit`，CLI：`flint`） |
| **状态** | **Accepted（新仓初始化基线）** |
| **创建日期** | 2026-12-10 |
| **产品定位** | macOS 原生纯 Rust（GPUI）极速轻量文本 / 代码编辑器（EditPlus 级秒开体验），内置一流 Git 工作台 |
| **性能与包体基线** | 继承 `JetGit` GPUI 壳实测门禁：热启动 `≤ 220 ms`（基线 206 ms）、10 Tab 内存 `≤ 50 MB`（基线 41 MB）、Release `.dmg` `< 8.5 MB`（基线 7.9 MB） |
| **代码迁移来源** | 从 `donglua/JetGit` 迁移纯 Rust 底座（`crates/jetgit-core`、`crates/jetgit-app`、`scripts/bench_gpui.sh`）；旧 Tauri 壳（`src/`、`src-tauri/`）留在原仓归档，不迁入新仓 |
| **外部工艺参考** | `chobitsX/githalo`（Apache-2.0，仅借鉴 GPUI 渲染与浮层工艺；若复用任何片段须在 `NOTICE` 标注归属） |

## 1. 为什么另开新仓，以及定位变化带来的设计调整

`FlintEdit` 不再只是“JetBrains 风格 Git 客户端”，而是把主轴升级为 **「EditPlus 级极速原生编辑器 + 内置 Git 工作台」**：

- **零历史包袱**：新仓从 Day 1 起就是纯 Rust Workspace，不再背负 `src/`、`src-tauri/`、`package.json` 或双版本并行维护成本。
- **Editor-first，而非 Git-only**：
  1. **无 Git 仓库也能秒开**：支持直接打开单个文件、无标题草稿（Untitled Scratchpad）或普通非 Git 目录；处于非 Git 环境时，顶栏分支/同步控件与侧栏 Git 面板自动收起，不阻断编辑。
  2. **导航优先级转向文件编辑**：`NavRail` 顶部默认首位是 `Files / Project (⌘1)`，其次是 `Changes / Commit (⌘0)`、`Stash (⌘2)`，底部为 `Git Log (⌘9)` 与 `Settings (⌘,)`。
  3. **单层统一 TabBar**：普通源码/文本 Tab（含大文件、编码与 EOL 切换）是一等公民，与 `WorkingDiff`、`CommitDiff`、`Merge` Tab 在同一条 40px `TabBar` 内无缝共存。

## 2. 新仓目录结构与 Crate 边界

### 2.1 Workspace 布局

```text
FlintEdit/
├── Cargo.toml                     # Workspace 根配置（纯 Rust）
├── LICENSE
├── NOTICE                         # 外部开源工艺归属声明（如有复用）
├── README.md
├── docs/
│   ├── rfcs/
│   │   └── 001-bootstrap-and-ui-architecture.md
│   ├── BENCHMARKS.md
│   └── screenshots/               # 固定 Demo 仓库 5 张视觉对照基线
├── scripts/
│   └── bench_gpui.sh              # 启动耗时、10 Tab 内存与 .dmg 包体门禁
└── crates/
    ├── flint-core/                # 迁自 jetgit-core：文本/编码/搜索/文件树 + Git 内核
    └── flint-app/                 # 迁自 jetgit-app：GPUI 壳（含 flint CLI 入口）
        └── src/
            ├── main.rs            # 应用启动 + macOS Overlay Titlebar + CLI 参数打开文件/目录
            ├── ui_kit/            # 通用 Design System（严禁依赖 flint-core 业务类型）
            │   ├── theme.rs       # 4 级表面层级 + 双轨主题同步 + WCAG AA 单测
            │   ├── icons.rs       # icon_assets!(FlintIcons, [...]) + 组合 AssetSource
            │   ├── components/    # button / panel_header / checkbox / split_pane / overlay / pill
            │   └── chrome/        # 无业务语义的 WorkbenchShell / TabStrip 骨架
            ├── workbench/         # WorkbenchController / TopToolbar / NavRail / TabBar / GitLogDrawer / StatusBar
            └── views/             # SourceEditor / EditableDiff / ChangesPanel / FileTreePanel / GitGraphView / MergeView
```

### 2.2 架构硬约束

1. **暂不先行拆 `crates/flint-ui`**：Phase 0–1 阶段通用原语直接落在 `crates/flint-app/src/ui_kit/components/` 与 `ui_kit/chrome/`，**只守一条纪律：严禁 `use` 任何 `flint-core` 或 Git 业务类型**；待 Phase 2–3 接口稳定或出现第二个消费方时，一次 `git mv` 抽成 `crates/flint-ui` 并由 `ui_kit` 二次导出。
2. **内核零改动迁移**：`jetgit-core` 整体迁入 `crates/flint-core`，首轮 UI 重构不修改 Git 对齐/Diff 核心数据结构（如 `AlignedRowKind`、`DiffHunk`）；全文件未变更行折叠保持 Non-Goal。
3. **业务层防腐隔离**：`workbench/` 与 `views/` 禁止直接 `use gpui_kit::...`，统一经由 `ui_kit` 消费主题、图标、原语与 `Editor` / `Input` / `tree-sitter` 底座。
4. **CLI 一体化入口**：支持 `flint <file>`（单文件秒开）、`flint <dir>`（按目录打开工作区）及 `flint`（恢复上次窗口或新建空草稿）。

## 3. 从 `JetGit` 迁移清单

| 类别 | `JetGit` 源路径 | `FlintEdit` 去向与处理方式 |
| :--- | :--- | :--- |
| **直接迁移并改名** | `crates/jetgit-core/` | 迁为 `crates/flint-core/`，包名改为 `flint-core`，保留全部单元测试与 Git 逻辑 |
| **直接迁移并重构 UI** | `crates/jetgit-app/` | 迁为 `crates/flint-app/`，Bundle ID 改为 `io.github.donglua.flintedit`（2026-12-11 用户决定，替代 RFC 示例的 `com.donglua.flintedit`），二进制与 CLI 名定为 `FlintEdit` / `flint` |
| **保留门禁资产** | `scripts/bench_gpui.sh`、`docs/BENCHMARKS.md`、`docs/screenshots/` | 迁入新仓，更新二进制路径与对比基线 |
| **移植对比度测试** | `src/utils/__tests__/contrast.test.ts` | 仅移植 WCAG AA（`≥ 4.5:1`）算法与断言到 `ui_kit/theme.rs` 的 `#[test]` |
| **明确不迁移** | `src/`、`src-tauri/`、`package.json`、Tauri 打包配置 | 保留在 `JetGit` 仓打 `v0.6.x` 归档，彻底不带入 `FlintEdit` |

## 4. Design System 与工作台架构（已核实 `gpui-kit 0.13.0` / `gpui-pre 0.3.16` API）

### 4.1 已静态核实的底层 API 清单

| API 能力 | 核查结论 | 证据位置 | 在 `FlintEdit` 中的用法 |
| :--- | :--- | :--- | :--- |
| `appears_transparent` / `traffic_light_position` / `app_owns_titlebar_drag` | ✅ 存在 | `gpui-pre-0.3.16`: `platform.rs:3009`、`window.rs:3677,1875,1927` | macOS Overlay 融合顶栏（红绿灯 `{14, 19}`，左侧留白 80px） |
| `icon_assets!` 宏（禁止 `AllAssets`） | ✅ 存在 | `gpui-kit-assets-0.13.0/src/lib.rs:71`（`AllAssets`: `:41`，`+1.02 MiB` 禁用） | 声明 `FlintIcons`（约 44 个 Lucide 图标，增量 `< 100 KB`）+ 组合 `AssetSource` |
| `svg().data(&[u8])` | ✅ 存在 | `gpui-pre-0.3.16/src/elements/svg.rs:56` | 仅作 `icon_assets!` 覆盖不到时的专有图形补充 |
| `BoxShadow`（含 spread / inset） | ✅ 存在 | `gpui-pre-0.3.16/src/style.rs:349-360` | 模态窗与锚点 Popover 阴影 |
| `uniform_list` | ✅ 存在 | `gpui-pre-0.3.16/src/elements/uniform_list.rs:22` | `FileTreePanel` 与变更列表虚拟滚动 |
| `Window::appearance()` / `observe_window_appearance` | ✅ 存在 | `gpui-pre-0.3.16/src/window.rs:3546,2910` | `ThemePreference::System` 初始化与系统外观变更订阅（`ThemeMode` 仅 `Light`/`Dark`） |
| `Theme::change` / `Theme::update` | ✅ 存在 | `gpui-kit-0.13.0/.../theme/mod.rs:419,308` | `AtomicU8` 无锁色板 + `gpui-kit` 全局 `Theme` 双轨同步 |
| `remember_focus` | ❌ 不存在 | 仅有 `window.focus(&handle, cx)` / `window.focused(cx)`（Focus Guide 核实，Phase 1 修正） | 由 `ui_kit/components/overlay.rs` 自建焦点往返恢复与失效兜底状态机 |

### 4.2 4 级表面深度与双轨主题（`ui_kit/theme.rs`）

纠正原 GPUI 原型倒置的深浅层级，统一采用 Lit Screen（Dark）/ Paper on Desk（Light）物理模型：

| 语义令牌 | Dark 目标值 | Light 目标值 | 用途 |
| :--- | :--- | :--- | :--- |
| `surface_editor` | `#1e2026` | `#ffffff` | 编辑器 / Diff 主画布（Dark 最深、Light 最亮） |
| `surface_rail` | `#23252a` | `#e8eaee` | 左侧 48px `NavRail` |
| `surface_panel` | `#24262a` | `#f3f4f6` | 左侧边栏（Files / Commit / Stash）与底部抽屉 |
| `surface_chrome` | `#282a2e` | `#eef0f3` | 顶栏、Tab 栏、面板 Header、状态栏 |
| `surface_overlay` | `#2d3035` | `#ffffff` | 弹窗、Popover、右键菜单、Tooltip |
| `surface_input` | `#1b1c1f` | `#ffffff` | 搜索框、Commit Message 输入框 |
| `surface_hover` / `active` / `selected` | `#33363b` / `#3a3e44` / `#2b3e5d` | `#e6e9ee` / `#dadee5` / `#d3e1f7` | 交互态与列表选中行 |
| `border_subtle` / `hairline` / `strong` | `rgba(255,255,255,0.07 / 0.045 / 0.18)` | `rgba(0,0,0,0.08 / 0.055 / 0.20)` | 半透明层级边界 |
| `backdrop_rgba` / `shadow_rgba` | `rgba(0,0,0,0.45)` / `rgba(0,0,0,0.36)` | `rgba(15,23,42,0.28)` / `rgba(35,42,52,0.16)` | 浮层遮罩与阴影 |
| `vcs_modified` / `added` / `untracked` / `deleted` / `conflict` | `#92b6ff` / `#8ec796` / `#e3aa83` / `#a8aeb8` / `#f5939d` | `#275c9e` / `#2c6739` / `#874a23` / `#575e68` / `#a93140` | Git 状态语义色 |

**双轨同步不变量**：`ThemePreference::{System, Dark, Light}` 持久化在配置中，通过 `Window::appearance()` + `observe_window_appearance` 解析为 `ThemeVariant::{Dark, Light}` 写入 `AtomicU8`，并**同步调用 `Theme::change` + `Theme::update`** 刷新 `gpui-kit` 全局色板，杜绝外壳与编辑器/输入框深浅分裂。

### 4.3 工作台空间骨架（`WorkbenchShell`）

```mermaid
flowchart TB
    Root["WorkbenchShell (Root Flex Column)"]
    Root --> TopBar["TopToolbar (44px, macOS Overlay 融合, 左侧 80px 红绿灯留白; 非 Git 目录隐藏分支/同步区)"]
    Root --> Body["Main Body (Flex Row, flex-1)"]
    Root --> StatusBar["StatusBar (24px, 左: 诊断/Toast, 右: Ln/Col · EOL · Encoding · Branch)"]

    Body --> Rail["NavRail (48px, surface_rail)"]
    Body --> HS["Horizontal SplitPane (Sidebar 288px | Center)"]

    Rail --> RTop["顶部: Files(⌘1) / Commit(⌘0)+Badge / Stash(⌘2)+Badge"]
    Rail --> RBot["底部: Git Log(⌘9) / Settings(⌘,)"]

    HS --> Sidebar["Left Sidebar (surface_panel, 可完全收起专注纯编辑)"]
    HS --> VS["Vertical SplitPane (EditorArea | GitLogDrawer)"]

    VS --> Center["EditorArea: 唯一单层 40px TabBar + Active View"]
    VS --> LogDrawer["GitLogDrawer (可折叠, 左: CommitGraph / 右: CommitDetailPane)"]

    Center --> Views["SourceEditor (含 Untitled) / EditableDiff / MergeView"]
```

核心交互约定（沿用已拍板决策）：
- **AI 扩展插槽**：`TopToolbar` 右侧与 `CommitComposer` 顶部预留 `Option<AnyElement>`（默认 `None`，界面零占位）。
- **Diff 精修**：`render_hunk_header` 直接读取 `DiffHunk` 已有的 `old_start/old_count/new_start/new_count` 渲染 `@@ -a,b +c,d @@`；Side-by-Side 占位行（`filler_background()`）改为斜线纹理（Hatched Filler，必选）；Overview Ruler 与 Commit 前缀胶囊作为 Phase 3 末尾可选加分项。
- **命令日志降级**：原 `BottomBar` 改为状态栏报错高亮点击展开的按需诊断抽屉。
- **列表虚拟化**：`FileTreePanel` 切换为 `uniform_list` 虚拟滚动。

## 5. 分阶段落地路线图

| 阶段 | 周期 | 核心交付物 | 退出标准 |
| :--- | :--- | :--- | :--- |
| **Phase 0：建仓迁移与实机探针** | 2–3 天 | 1. 初始化 `donglua/FlintEdit` 纯 Rust Workspace，迁入 `flint-core`、`flint-app` 与 `bench_gpui.sh`，改名编译通过<br>2. 实机验证 `appears_transparent` + 红绿灯定位 + `Blurred` 稳定性、验证 `FlintIcons` 组合 `AssetSource` 与体积增量<br>3. 落地 `ui_kit/theme.rs` 的 WCAG AA（`≥ 4.5:1`）`#[test]` 与 5 张视觉对照基线 | `cargo test` 全绿；`flint` 可编译运行；残余探针结论落盘 |
| **Phase 1：Design System 底座** | 1 周 | 1. 重写 `ui_kit/theme.rs`（4 级 Dark 层级、半透明边框、VCS 色、`AtomicU8` + `Theme::change/update` 双轨同步）<br>2. 落地 `ui_kit/icons.rs`（`icon_assets!` + 统一 `icon()` 封装）<br>3. 在 `ui_kit/components/` 落地 6 个零业务依赖原语（`button`、`panel_header`、`checkbox`、`split_pane`、`overlay`、`pill`） | 全仓零旧倒置色值；图标增量 `< 100 KB`；原语具备单测或示例 |
| **Phase 2：壳层重构与无 Git 模式** | 1.5 周 | 1. 启用 macOS Overlay 顶栏与交通灯定位<br>2. 先纯重构拆出 `WorkbenchController`，再切换 `WorkbenchShell`、`TopToolbar`、`NavRail`（`Files` 居首）与单层 40px `TabBar`<br>3. 补齐单文件 / 非 Git 目录 / Untitled 草稿秒开路径，非 Git 环境自动隐藏 Git 控件<br>4. `GitGraphView` 迁入底部 `GitLogDrawer`，`BottomBar` 降级为按需诊断抽屉 | 单文件秒开与完整 Git 工作台两条路径均跑通；`⌘0/1/2/9` 与 `SplitPane` 顺滑；惰性构造契约不破坏 |
| **Phase 3：核心视图精修与虚拟化** | 1.5 周 | 1. 精修 `FileTreePanel` 并切换 `uniform_list` 虚拟滚动<br>2. 精修 `EditableDiff`（紧凑图标栏、`DiffHunk` 范围条、斜线 Filler、圆角 Checkbox）<br>3. 精修 `ChangesPanel` + `CommitComposer`、锚点 `BranchPopover` 与带阴影/焦点恢复的 `OverlayCard`<br>4. *可选加分项*：Diff Overview Ruler、Commit 前缀胶囊 | 消除全部纯文本临时胶囊与 Unicode 替代图标；万级文件树滚动无掉帧 |
| **Phase 4：Light 主题、原生打磨与 v0.1.0 发布** | 1 周 | 1. 补齐 Light 主题与 `ThemePreference::System` 外观跟随<br>2. 窗口失焦态弱化、按 Phase 0 结论决定是否开启毛玻璃<br>3. 执行 `scripts/bench_gpui.sh`（启动 `≤ 220 ms`、10 Tab 内存 `≤ 50 MB`、`.dmg < 8.5 MB`）与中英文 IME 人工验收<br>4. 打包发布 `FlintEdit v0.1.0` | 全部视觉、WCAG AA、性能与 IME 门禁通过 |

## 附录 A：Linux 兼容规划（Phase 1 追加，2026-12-11）

> 修正 RFC 正文的 macOS-only 定位：**macOS 优先、Linux 为一等兼容目标，
> 不是事后移植。** 纯 Rust GPUI 壳在 Linux x86_64 上可运行。
> 完整规划见 [docs/linux.md](../linux.md)，本附录只记决策点。

- **app_id**：`io.github.donglua.flintedit`（2026-12-11 定稿，替代
  本文档示例的 `com.donglua.flintedit`）。三处逐字一致：`main.rs` 的
  `APP_ID`、Linux 桌面文件名、同一文件里的 `StartupWMClass`；macOS
  Bundle ID 同样用此值。
- **平台分支**：macOS Overlay 顶栏 / 红绿灯 / 80px 留白 / 毛玻璃是
  macOS 专属，Linux 用原生标题栏与窗口控件；不得把 macOS 假设写进
  通用 `ui_kit`；主题 / 图标 / 原语保持平台无关。
- **落地物（Phase 1）**：`docs/linux.md`、`scripts/package_linux.sh`、
  `packaging/linux/io.github.donglua.flintedit.desktop`、
  `bench_gpui.sh --linux`（`.dmg` 门禁改为 `.tar.gz` 体积门禁，另立
  Linux 基线）。`assets/icons/128x128.png` 尚未补齐，首次 Linux
  打包前须补，否则打包脚本明确报错。
- **CI 决策待定**：JetGit Linux CI 固定 ubuntu-22.04（glibc 2.35），
  该镜像 2027-04-17 完全停止支持；FlintEdit 接 CI 时三选一
  （glibc 2.35 容器 / ubuntu-24.04 / musl），Phase 4 发布前决策。
- **验证分工**：Linux 构建与 `cargo test -p flint-core` 在有 Rust
  工具链的 Linux 环境可验证，与 macOS 实机探针分开记录；
  Phase 1 本轮因本机无 cargo 工具链且禁止运行构建脚本，Linux
  实测尚未跑出，只落规划与脚本，不谎称已验证。

## 附录 B：Phase 2 落地记录（2026-12-11）

- **防腐隔离收口**：`workbench/` 与 `views/` 不再有任何 `gpui_kit::` 代码
  引用（全仓 grep 核查通过）；`MouseDownEvent`、`BoxShadow`、
  `WindowAppearance`、`Subscription` 一律经 `ui_kit::prelude` 中转。
  `theme.rs` 的 `status_color` / `status_glyph` 改收 `ui_kit` 本地枚举
  `UiFileStatus`，内核 `FileStatusKind` → UI 的转换只落在
  `workbench::ui_file_status`（穷尽匹配）；泳道色板长度改由本地常量
  `LANE_PALETTE_LEN = 8` 锁住。`ui_kit/editor_host.rs` 仍 `use flint-core`
  的文本编码/符号类型（Phase 1 既有状态，非 Git 业务类型，本阶段未动）。
- **NavRail**：`workbench/nav_rail.rs`（`WorkspaceMode` / `NavRailItem`，
  顺序 Files ⌘1 / Changes ⌘0 / Stash ⌘2 / Git Log ⌘9 / Settings ⌘,
  顶部三项、底部两项）；非 Git 模式下 Git 专属三项自动收起，快捷键走
  进来时给提示而不切面板；图标未定稿，轨上暂用文字标签 + 快捷键提示。
- **单层统一 TabBar**：`TAB_BAR_HEIGHT_PX = 40.0`（原 28px），
  source/text 与 WorkingDiff / CommitDiff / Merge 共用同一条。
  注：Dock 中心组的分组条（`PanelStyle::Auto`）是 gpui-kit Dock 自带，
  与这条 40px TabBar 是两层东西，Phase 2 未动它。
- **非 Git 模式**：`flint <file>` 单文件秒开（父目录作纯编辑工作区）、
  `flint` 无参数且 cwd 不是仓库时开空草稿（`scratch:untitled-1`）、
  非 Git 目录按普通目录打开（文件树走纯文件遍历，不依赖 git）。
  决策 #50 的全屏初始化遮罩降级为顶部可关闭横幅（初始化按钮仍在）。
  状态栏分支在无仓库时不再显示 `(未知)`（`branch_name` 无仓库返回空）。
  非 Git 窗口默认收起底栏 Git 日志；左 Dock 组里仍留有 Changes 面板
  Tab（Dock 布局在 `new()` 时定死，Phase 2 只做到默认切到文件树，
  彻底移出面板是 Phase 3 的事）。
- **Overlay 与系统外观**：`overlay_card` 接 `theme::overlay_shadow`
  （`BoxShadow` 单层：下偏 8px / 模糊 12px / 颜色取色板 `shadow`；
  模糊取 CSS 24px 的一半，因 GPUI 的 `blur_radius` 是高斯 σ）。
  `Workbench::new` 里挂 `cx.observe_window_appearance` 订阅，开窗当下
  按真实外观纠正一次主题；偏好非 `System` 时不跟随。
  焦点往返仍用 `window.focused(cx)` / `window.focus(&handle, cx)`，
  未发明 `remember_focus`。
- **未验证（Mac 实机待办）**：本轮无 cargo 工具链，未跑任何构建与测试；
  `cargo test -p flint-app`（含新增的 `nav_rail` / `overlay_shadow` /
  `UiFileStatus` 单测）、单文件秒开、草稿落盘恢复、NavRail 切换、
  外观跟随、阴影视觉、⌘0/1/2/9/, 快捷键、40px TabBar 观感均待 Mac
  实机验证。`assets/icons/128x128.png` 仍缺失（首次 Linux 打包前须补）。

## 附录 C：Phase 3 落地记录（2026-12-11）

- **文件树虚拟化**：`FileTreePanel` 改 `uniform_list`（行高 20px，
  只渲染可视区间，`flatten_tree` 仍为纯函数）；目录展开箭头改
  `FlintIcons` 的 Chevron 图标；新增万级文件摊平单测。
- **EditableDiff 精修**：`render_hunk_header` 直接读 `DiffHunk` 的
  `old_start` / `old_count` / `new_start` / `new_count` 渲染
  `@@ -a,b +c,d @@`，另加 `Hunk n/m · 行 x–y` 范围条；Filler 占位行
  改 Canvas 45° 斜线纹理（Hatched Filler，必选）；Hunk 操作与上下
  跳转改图标按钮；行级勾选改 `ui_kit` 的圆角 `checkbox_box`。
- **ChangesPanel 精修**：分支切换、`Fetch` / `Pull` / `Push`、
  暂存/取消暂存、加入 `.gitignore`、丢弃一律改 `FlintIcons` 图标；
  当前分支改 6px 实心圆点标记；`FlintIcons` 由 44 增至 47
  （`ArrowDownToLine` / `ArrowUpFromLine` / `Ban`），图标增量仍待
  Mac 实测复核（< 100 KB 门禁）。
- **BranchPopover**：卡片改 `ui_kit` 的 `overlay_card`（带 `BoxShadow`
  投影）；打开时经 `OverlayFocus` 记住焦点，Esc/回车/确认/行内按钮
  关闭时经 `hide_and_restore` 还回去。定位仍走 Dock 居中遮罩
  （与其它弹窗同一 `pt(64.)` 基线），锚定到分支按钮的触发点定位
  是后续工作。
- **左 Dock 非 Git 彻底移出 Changes**：`apply_workspace_mode` 在
  `attach_repo` / `attach_plain_directory` 末尾用 `set_dock` 按模式
  重建左栏 —— 非 Git 只留文件树，Git 恢复变更 + 文件树（+ 已构造的
  Stash）；顺序由纯函数 `left_dock_panel_names` 锁住并单测。
- **中心组两层 TabBar（未完全消除）**：查官方 API 后确认去不掉 ——
  `PanelStyle` 只有 `Auto` / `TabBar` 两档，无隐藏档；
  `Panel::title_bar() -> false` 只对单面板组生效，多面板组一定画
  Tabs。中心组常驻 Diff + 编辑器两个面板，单层化需把 Diff 做成
  TabHost 里的一个 Tab，是 Phase 4 架构改动，不在 Phase 3 硬塞。
- **可选加分项（已落地，无需再做）**：Diff Overview Ruler 与 Commit
  前缀胶囊在 Phase 3 勘查时确认早已存在（标尺在 `editable_diff.rs`，
  前缀胶囊在 `changes.rs` 的 `CONVENTIONAL_PREFIXES`），不再重复实现。
- **未验证（Mac 实机待办）**：本轮无 cargo 工具链，未跑任何构建与测试；
  `cargo test -p flint-app`（含新增的虚拟化 / Hunk 行号 / 斜线 Filler /
  图标 / 焦点往返 / 左栏顺序单测）、万级文件树滚动帧率、斜线 Filler
  与阴影视觉、BranchPopover 焦点往返、非 Git 窗口左栏均待 Mac 实机验证。
  `assets/icons/128x128.png` 仍缺失（首次 Linux 打包前须补）。

## 附录 D：Phase 4 落地记录（2026-12-11）

- **Light 主题定稿**：表面与 VCS 色逐字取自 RFC §4.2；RFC 未定义的
  正文色（`#1e2026`）、次要文字（`#575e68`）与 Diff/Merge 底色是
  Phase 4 的定稿选择，不再是 Phase 1 占位。实算（与单测同一算法）：
  正文在 6 个 Light 表面上最小 13.52，次要文字最小 5.44，Diff/Merge
  底色上正文最小 13.34，泳道色在白底上最小 4.99，全部 ≥ WCAG AA 4.5:1。
  另修一处双主题共用的缺口：强调色 `#3574f0` 配白字仅 4.28，加深为
  `#2f66d0` 后白字 5.34。默认偏好仍是跟随系统
  （`ThemePreference::System`，2026-12-11 定稿，不改默认深色），
  深浅两套按系统外观切换。
- **毛玻璃决策：默认不开**。Phase 0 计划的 macOS 实机探针
  （`appears_transparent`、红绿灯定位、`Blurred` 稳定性）从未在 Mac
  上跑过，无探针数据，不编造结论。当前代码里没有任何透明背景设置
  （`main.rs` 的 `WindowOptions` 未设 `appears_transparent`，
  `docs/linux.md` 只把毛玻璃列为 macOS 专属项），窗口为不透明默认
  背景。开启条件：Mac 实机探针通过（`appears_transparent` +
  `Blurred` 稳定、无闪烁/撕裂）后，由后续附录更新决策；探针前不开启。
- **中心组单层 TabBar（Phase 4 完成）**：Diff 不再是中心 Dock 组的
  独立面板，改做 `TabHost` 里的一个 Tab（`diff_view` + `showing_diff`，
  打开 Diff / Stash 预览时切页 + 切中心面板，激活文件 Tab 即回编辑器），
  中心组只剩 TabHost 一个面板，40px TabBar 是唯一 Tab 条（RFC §4.3 原意）。
  遗留：拓扑图与合并解决器仍是中心组的 Dock 面板，打开时分组条会再次
  出现——把它们也收进 TabHost 是后续工作，不在本阶段硬塞。
- **脏标记换形状**：Tab 标题不再拼 `●`，Tab 条按 `is_dirty` 在标题前
  画 8px 实心圆点（干净时用 Tab 底色隐形，保持对齐，沿用 Phase 3
  分支标记的写法）；全仓功能性 Unicode 替身图标至此清零（剩余命中
  均为注释）。
- **NavRail 图标化**：轨上画 `FlintIcons` 图标 + 快捷键小字，不再画
  中文标签（2026-12-11 Linux 实机截图核对后定稿）。映射：Files `Folder`、Changes `GitBranch`、
  Stash `Clock`、Git Log `History`、Settings `Settings`，不新增图标
  （仍为 47 个）。GPUI 侧没有已验证过的 tooltip API（本仓库与源仓
  均无 `.tooltip()` 用法），文字提示暂用快捷键小字 + 面板标题承担，
  不发明调用。
- **窗口失焦态弱化**：`window.is_focused()`（gpui 0.3.x 公开 API）
  读窗口聚焦态；失焦时激活 Tab / Diff 芯片的文字退为次要文字色，
  NavRail 激活项退平（背景与未激活项相同），状态栏分支徽标的强调色
  退为次要文字色；失败入口保持危险色不变。焦点变化时 GPUI 重绘窗口，
  观感待实机验证。
- **Settings 面板落地**：左栏 Dock 面板（与 Stash 同组惰性构造），
  三项全部是已存在的概念：主题偏好（跟随系统 / 深色 / 浅色）、
  界面字号（11–18px）、编辑器字号（11–20px），默认 13px。持久化
  为 `app_data_dir()/settings.json`，缺失/损坏/字段非法时整份回默认，
  绝不 panic；启动时读盘生效，改动即保存、即生效（主题变更重应用
  + 重订阅系统外观，字号变更经 `theme::set_font_sizes` 重应用主题）。
- **未验证（Mac / Linux 实机待办）**：本轮无 cargo 工具链，未跑任何
  构建与测试；`cargo test -p flint-app`（含新增的 Light AA / 强调色 /
  字号存储 / 设置 JSON / NavRail 图标单测）、单层 TabBar 观感与 Diff
  Tab 切换、脏标记圆点观感、NavRail 图标观感、Settings 面板观感与
  持久化、失焦弱化观感、Light 主题视觉基线、性能门禁（启动 ≤220ms、
  10 Tab 内存 ≤50MB、`.dmg` / `.tar.gz` <8.5MB）、中英文 IME 验收均
  待实机验证。Linux 实机截图（2026-12-11）已证明应用能在 Linux 上
  跑起来，但性能数字没有，不编造。`assets/icons/128x128.png` 仍缺失
  （首次 Linux 打包前须补齐）。

## 附录 E：Settings 改为模态窗（2026-12-11）

- **背景**：Phase 4 把 Settings 落为左栏 Dock 面板；2026-12-11
  改为模态窗交互（Linux 实机验证后定稿）。
- **改动**：Settings 从左栏 Dock 面板移出，不再占面板位置；NavRail 底部
  Settings 图标（`⌘,`）与菜单“设置…”改为打开模态窗。模态窗用已有的
  `OverlayCard`（`BoxShadow` 投影）与 BranchPopover 同一套焦点往返写法：
  打开时 `OverlayFocus.capture_from` 记住焦点，Esc / 回车确认 / 关闭按钮 /
  点击遮罩关闭时经 `hide_and_restore` 把焦点还回去；遮罩盖住整个窗口，
  打开时编辑器内容不可交互。打开时轨的高亮保持在当前面板上（模态窗不
  切换左栏面板，关窗后高亮不应错位）。
- **不变**：三项设置一个不少（主题偏好跟随系统 / 深色 / 浅色，默认跟随
  系统不变；界面字号 11–18px；编辑器字号 11–20px，默认 13px）；持久化
  仍是 `app_data_dir()/settings.json`，缺失 / 损坏 / 字段非法时整份回默认，
  绝不 panic；改动即保存、即生效；每次打开从盘上重读一份快照。
- **附带修复**：Phase 4 的 `SettingsPanel` 漏了
  `impl EventEmitter<SettingsEvent>`（全仓其它发事件的实体都有），
  `cx.emit` 与 `cx.subscribe_in` 都要求这个实现——此前无人跑过构建所以
  没被发现；本次随改名补上。
- **未验证（实机待办）**：模态窗的编译、焦点往返、Esc / 回车 / 点击遮罩
  关闭、关闭按钮、字号即时生效、遮罩下编辑器不可交互，均待 Mac / Linux
  实机验证。
- **Linux 编译修复（与模态窗同批推送，实机 patch）**：Linux 上编译
  Phase 4 的 head 失败，patch 覆盖 8 个文件，逐项落实如下——
  (1) `theme.rs` 删掉一处重复粘贴的残行（函数结尾后多了一行
  `Hsla { h, s: s_, l, a: 1.0 }` 和一个多余的 `}`），这是语法错误；
  (2) `icon_assets!` 里三个名字与 gpui-kit 内置的 Lucide 集对不上，
  改名：`History`→`ClockArrowUp`、`Trash2`→`Trash`、`Filter`→`Funnel`
  （图标总数仍为 47；`nav_rail.rs` 的 GitLog 映射与图标断言同步改，
  patch 漏了测试断言里的 `"history"`，一并改掉）；
  (3) 返回 `div().id(...)` 的函数返回类型从 `Div` 改为 `Stateful<Div>`
  （`.id()` 返回的就是 `Stateful`）：`dock.rs` 的 NavRail 按钮、
  `settings.rs` 的主题选项行（模态窗后的新代码）；
  (4) `window.is_focused()` 不存在，改为 `window.is_window_active()`
  （`dock.rs` / `tabs.rs` / `status_bar.rs`），相关注释里“`is_focused`
  是公开 API”的说法一并改掉——附录 D 里同一说法是错的，附录 D 正文
  不改写，在此纠正；
  (5) `impl EventEmitter<SettingsEvent>` 已在模态窗改动里随改名补上。

## 附录 F：布局对齐效果图——单面板组、面板头、分支胶囊（2026-12-11）

- **两层 tab 消掉**：左栏与中心改为**单面板组**——同一时刻只挂一个
  面板，NavRail / 动作切换时经 `show_left_panel` / `show_center_panel`
  整体替换布局（`set_dock` / `set_center`），各面板
  `Panel::title_bar() -> false`。gpui-kit 的 `PanelStyle` 只有
  `Auto` / `TabBar` 两档、没有隐藏档，但单面板组 + `title_bar`
  为 false 时分组条与朴素标题都不画。拓扑图 / 合并解决器 / 全局搜索
  打开时替换中心单面板，不再与编辑器同组，分组条不会回来；
  点文件 / 看 Diff 经 `show_editor` 切回 TabHost。`set_dock` 保留
  被替换 dock 的尺寸与开关状态，用户拖过的栏宽不丢；代价是用户
  手工拖拽重排的 Dock 布局在切面板时会被重置为单面板（固定壳子
  是本应用的预期形态，NavRail 是唯一的面板切换器）。
- **面板头**：左面板自带 32px `panel_header`——文件树
  `FILES · PROJECT`、变更 `CHANGES · LOCAL`、Stash `STASH · N`
  （刷新 / 新建操作在面板头右侧）。
- **分支胶囊移到顶部**：窗口内容顶部 40px chrome 条显示
  `分支名 ↑ahead ↓behind`（有上游时双计数都显示；无上游只显示
  分支名，避免 `↑0 ↓0` 误导；非 Git 不画整条）。点击沿用
  `BranchPopover`。变更面板内的分支切换下拉随之移除
  （`ChangesEvent::SwitchBranch` 一并删除，切换统一走弹窗）。
  Linux 为原生标题栏，胶囊在内容区顶部；macOS Overlay Titlebar
  仍是后续实机探针的事。
- **验证（instabox Linux 实机）**：`cargo test -p flint-core`
  229 passed、`cargo test -p flint-app` 369 passed；深色主题
  截图确认左栏 / 中心无 Dock 分组条、面板头在位、顶部胶囊带
  ahead/behind 计数、点胶囊打开 BranchPopover、拓扑图替换中心
  且无分组条、点文件切回编辑器。

## 附录 G：布局小差距收尾（2026-12-11）

- **面板头与 TabBar 齐平**：`panel_header` 从 32px 提到 40px，
  与中心统一 TabBar 同高；`FILES · PROJECT`、`CHANGES · LOCAL`、
  `STASH · N` 三个左面板一致。附录 F 中 32px 的记录保留为历史，
  以本附录为准。
- **状态栏去重**：分支与 ahead/behind 只在顶部胶囊显示一次；
  状态栏保留「就绪 / 读取中」、失败入口、撤销回滚、大文件提示、
  Toast、Ln/Col、编码与 EOL。
- **NavRail 高亮回落**：从拓扑图经 `show_editor` 切回编辑器 /
  Diff 时，若高亮是 GitLog，回到左栏实际显示的面板；其它高亮
  不乱跳。纯函数 `nav_active_after_show_editor` 有单测锁定。
- **NavRail 标签与选中态**：图标下改为英文标签
  Files / Commit / Stash / Log / Settings，快捷键以 8px 小字
  保留在标签下方；选中态改为 42px 内缩圆角柔和高亮
  （`surface_active`），不再整轨宽亮蓝，悬停用 `surface_hover`。
- **Settings 模态窗居中**：选择窗口内垂直居中（不是上三分之一）；
  其它弹窗仍沿用 `pt(64.)` 顶部基线。遮罩与焦点往返不变。
- **合并解决器与全局搜索验证**：演示仓库合并 `origin/main`
  造出 README 冲突，变更面板显示 Merge 进行中与冲突标记；
  点冲突文件打开三方合并解决器，Ours / Result / Theirs 与
  冲突操作完整渲染，中心单面板无分组条。验证后 `git merge
  --abort` 恢复演示仓库（ahead 2 / behind 1、本地修改、未跟踪
  文件与 stash 均保留）。全局搜索 `Ctrl+Shift+F` 输入 `hello`
  命中 `src/main.rs:2`，替换中心单面板且无分组条。
- **验证（instabox Linux 实机）**：`cargo test -p flint-core`
  229 passed、`cargo test -p flint-app` 371 passed（新增
  NavRail 标签与高亮回落单测）、`cargo build -p flint-app`
  通过（仅既有 `icons.rs` unused doc comment warning）。
  深色主题截图确认主界面、编辑器、变更面板、Settings 居中、
  全局搜索、拓扑图与切回编辑器后的 Commit 高亮、合并解决器。
- **仍剩差距**：Linux 顶部仍有独立 40px chrome 条，macOS
  Overlay Titlebar 与毛玻璃仍待实机探针；性能门禁、IME 与
  macOS 视觉基线未在本轮验证。

## 附录 H：包体门禁按平台重定（2026-12-12）

- **背景**：正文与附录 A 的双平台 < 8.5 MB 包体门禁是 tree-sitter
  语法包之前的基线。语法包之后 macOS `.dmg` 实测约 9.92 MiB、
  Linux `.tar.gz` 实测 15,768,683 B（约 15.0 MiB，裸二进制
  44.7 MiB，Linux 侧多 wgpu + Vulkan + Wayland/X11 双会话栈），
  两个平台都超 8.5 MB；同一 Linux 二进制 xz -6 压缩约 10.3 MiB。
  实测记录见 `docs/BENCHMARKS.md` 第十一节。
- **决策（2026-12-12 定稿，方案 B 按平台重定）**：macOS
  `.dmg` 门禁 ≤ 11 MiB；Linux 打包格式由 `.tar.gz` 改为
  `.tar.xz`（xz -6，解包需 xz），门禁 ≤ 11 MiB。双平台
  < 8.5 MB 门禁 **superseded**，正文与附录 A 的旧数字保留为
  历史记录，以本附录为准。
- **落地**：`scripts/package_linux.sh` 产出 `.tar.xz`；
  `scripts/bench_gpui.sh` 的 `.dmg` 与 `--linux` 包体判定改为
  ≤ 11 MiB；README、`docs/linux.md`、`docs/BENCHMARKS.md`、
  CHANGELOG 口径同步。BENCHMARKS 第一至十节的旧 `.dmg ≤ 15 MB`
  是 JetGit 时代门禁，保留为历史基线记录。
- **未动**：热启动 ≤ 220 ms 与 10 Tab 内存 ≤ 50 MB 门禁不变
  （内存口径 2026-12-12 定稿为维持不变）。

## 附录 I：功能对齐审计修复批次 3 / 4 落地（2026-12-12）

- **背景**：`docs/FEATURE_AUDIT.md` 初审（head `caac02cb`）42 项
  判定 ✅ 8 / ⚠️ 28 / ❌ 6，v0.1.0 发布标准未达成。批次 1–2
  已修复 Pull 策略、合并解决器入口、行级暂存配对与文件管理
  基本操作；本附录记录批次 3 / 4 的落地内容，正文与既有附录
  不改写，冲突时以本附录与审计文档的最新判定为准。
- **批次 3（提交流与分支）**：Amend 勾选回填上次提交完整信息、
  取消恢复原草稿；提交信息历史从 `git log` 读最近 20 条点击
  回填；Commit & Push，Push 失败提示提交保留在本地。分支弹窗
  列出远程分支并可 track-switch；分支胶囊旁常驻标签入口，
  Linux 可打开标签弹窗。NavRail 不再显示快捷键小字，只保留
  图标与英文标签，快捷键在菜单标注与键位绑定中。
- **批次 4（Git Log / Blame / 多窗口）**：Git Log 改为底部
  抽屉（与命令日志互斥），新增分支选择器、方向键导航与提交
  详情补全（完整信息、作者、日期、按目录分组文件列表）；
  提交右键菜单 Reset 三档（Soft / Mixed / Hard），
  Cherry-Pick / Revert 实机执行验证。Blame 按提交分组着色、
  未提交行 `Local` 标记、点击跳转对应提交。多窗口：
  `Ctrl+N`（macOS `Cmd+N` 代码分支）与文件菜单新建空窗口；
  退出保存全部仓库窗口、单独关窗移出恢复列表；无参数启动
  恢复仓库窗口，`state.json` 新增 `expanded_dirs` /
  `left_panel`（`#[serde(default)]` 兼容旧格式）恢复展开
  目录与左栏面板。
- **验证**：Linux 构建与单测（flint-core 243、flint-app 410
  个测试）、GUI 截图（Git Log 抽屉、Blame、`Ctrl+N` 空窗口、
  退出落盘、无参数回退）；热启动 115 ms 为无 GPU VM 参考值，
  Linux `.tar.xz` 10.27 MiB。判定更新为 ✅ 15 / ⚠️ 22 / ❌ 5。
- **未验证 / 未达成**：macOS 整体（构建、`Cmd+N` 与菜单、
  Overlay Titlebar 探针、IME、`.dmg` 打包）未实机验证；
  10 Tab 内存门禁 ≤ 50 MB 未通过（VM 实测 132 MB PSS，
  真 GPU 待复测，口径暂不动）；Wayland / X11 桌面验收清单
  未跑；v0.1.0 未发布、未打标签。

## 附录 J：Markdown 预览落地记录（2026-12-12）

- **解析器**：flint-core 新增零依赖手写 Markdown 解析器，产出 AST，
  覆盖 ATX/Setext 标题、段落、嵌套/任务列表、围栏/缩进代码块、
  引用、对齐表格、分隔线、链接、图片占位、行内强调/删除线/代码、
  自动链接、front matter 跳过、HTML 剥离降级；解析永不失败。
  不引入第三方 Markdown crate，包体积门禁依赖面不受影响
  （打包体积未实测）。
- **三模式**：`.md` / `.markdown` Tab 在 TabBar 右侧出现
  Source / Split / Preview 分段控件，`Ctrl+Shift+V`（macOS
  `Cmd+Shift+V` 代码分支）循环切换，视图菜单有入口；模式按路径
  记在 TabHost，默认 Source。Split 左源码右预览、编辑实时刷新；
  预览只用主题 token，深浅共用；解析上限 1 MiB，超限截断提示。
- **验证**：Linux（Xvfb + Mesa lavapipe）深浅主题截图；单测
  flint-core 254、flint-app 411 passed（另有 1 个既有计时抖动
  单跑通过）。审计第 8 项判定 ❌ → ⚠️，汇总 ✅ 15 / ⚠️ 23 / ❌ 4。
- **限制 / 未验证**：图片只画占位，本地/远程均不加载；链接只
  着色不可点击；非完整 CommonMark（链接引用定义、脚注、公式、
  Mermaid 不支持，降级文本）；macOS 菜单、快捷键与渲染未实机
  验证；v0.1.0 未发布、未打标签。
