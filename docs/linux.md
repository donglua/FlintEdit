# FlintEdit Linux 兼容规划（Phase 1）

> 定位修正：**macOS 优先、Linux 为一等兼容目标，不是事后移植。**
> FlintEdit 是纯 Rust GPUI 壳，同一套 `flint-core` / `flint-app`
> 在 Linux x86_64 上可直接构建运行；RFC-001 原文只写 macOS，
> 本文件是 Phase 1 追加的 Linux 修正说明，与 RFC-001 附录 A 对应。

## 1. 目标平台

| 项 | 目标 |
| :--- | :--- |
| 架构 | Linux x86_64（首批；aarch64 随打包脚本架构分支预留） |
| 会话 | Wayland 与 X11 双会话，各跑一遍验收 |
| glibc | ≥ 2.35（Ubuntu 22.04 / Debian 12+；与 JetGit `docs/LINUX.md` 同口径） |
| 渲染后端 | `gpui-pre-linux`（默认同时启用 wayland 与 x11）+ Vulkan / wgpu |
| 二进制 / CLI | 与 macOS 一致：`FlintEdit` / `flint`（不改名） |
| app_id | `io.github.donglua.flintedit`（三处逐字一致，见 §4） |

## 2. 平台分支：什么是 macOS 专属

以下只在 macOS 上启用，**不得把 macOS 假设写进通用 `ui_kit`**：

- Overlay 顶栏 / 红绿灯（traffic lights）/ 顶栏左侧 80px 留白 / 毛玻璃（`Blurred`）；
- 原生菜单栏（仅 macOS 装）。

Linux 用原生标题栏与窗口控件（合成器自带关闭/最大化/最小化），
`WindowOptions.app_id` 照常设置（Wayland 靠它关联图标与任务栏分组）。

平台无关、两端共用的部分：`ui_kit` 的主题（`theme.rs` 双轨色板）、
图标（`icons.rs` 的 `FlintIcons` + `AppAssets`）、6 个原语
（`components/`）、`flint-core` 全部逻辑。平台分支只存在于
`platform/`（修饰键、等宽字体候选、文件管理器打开方式）与开窗路径。

## 3. 依赖与构建

系统开发库（JetGit `docs/LINUX.md` 同口径，需预装）：

```sh
# Debian / Ubuntu
sudo apt install libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libdbus-1-dev \
  libssl-dev libvulkan-dev mesa-vulkan-drivers libgl1-mesa-dri
```

> **运行时 GPU 依赖（2026-12-11 instabox 实机发现）：** FlintEdit
> 的渲染走 wgpu / Vulkan，运行时必须能找到 GPU 适配器。无 GPU 的
> VM / 容器里如果没装 Mesa 软件渲染驱动（`mesa-vulkan-drivers`
> 含 lavapipe 软件 Vulkan、`libgl1-mesa-dri`），wgpu 初始化会
> **无声挂死**：进程活着、窗口永远不出来、stderr 没有任何日志，
> 前台跑也无输出。补装这两个包后窗口立刻正常出现。真 GPU
> 环境一般自带厂商驱动，不受影响；纯 SSH 无图形会话起不来 GUI
> 是另一回事，属预期行为。

构建与内核验证：

```sh
cargo build -p flint-app --release        # 完整应用
cargo test -p flint-core                   # 内核快速验证（flint-core 零 GUI 依赖）
cargo test -p flint-app                    # 含 ui_kit 的 WCAG AA 与原语单测
```

## 4. 打包：`scripts/package_linux.sh` + 桌面入口

`scripts/package_linux.sh`（Phase 1 从 JetGit `scripts/package_linux.sh`
适配而来）与 `packaging/linux/io.github.donglua.flintedit.desktop`：

```sh
./scripts/package_linux.sh [--version <v>] [--skip-appimage]
# 产出：release-assets/FlintEdit-<ver>-linux-<arch>.tar.xz（xz -6 压缩，解包需 xz）
#   内容：flint / io.github.donglua.flintedit.desktop / flint.png / install.sh
# AppImage 仅在装有 appimagetool 时额外生成。
```

`install.sh` 装到用户目录（无需 sudo）：

- `~/.local/bin/flint`
- `~/.local/share/icons/hicolor/128x128/apps/flint.png`
- `~/.local/share/applications/io.github.donglua.flintedit.desktop`

### app_id 三处逐字一致

`io.github.donglua.flintedit` 必须在以下三处**逐字一致**
（2026-12-11 用户决定，替代 RFC 示例的 `com.donglua.flintedit`）：

1. `crates/flint-app/src/main.rs` 的 `APP_ID`；
2. `packaging/linux/io.github.donglua.flintedit.desktop` 的**文件名**；
3. 同一 `.desktop` 文件里的 `StartupWMClass`。

macOS Bundle ID 同样用此值（仓库里目前没有 `packaging/macos/Info.plist`，
将来加 macOS 打包时必须用同一值，不要另起一个）。

### 待办：应用图标

打包脚本要求 `assets/icons/128x128.png` 存在；FlintEdit 仓库里目前
还没有 `assets/icons/`（JetGit 的图标在旧 Tauri 壳里，未迁移）。
首次 Linux 打包前须补一张 128x128 图标，否则脚本会明确报错退出，
不静默产出无图标的包。

## 5. 性能门禁：Linux 变体

`scripts/bench_gpui.sh` 增加 `--linux` 变体（Phase 1 落地包体门禁）：

- 包体门禁按平台重定（2026-12-12 拍板，RFC-001 附录 H）：macOS
  `.dmg` ≤ 11 MiB，Linux `.tar.xz` ≤ 11 MiB（xz -6 实测约
  10.3 MiB，gzip 约 15.0 MiB 故改 xz）；双平台 < 8.5 MB 是语法包
  之前的基线、两平台都已超，superseded。AppImage 体积暂不设门禁，
  只在 `package_linux.sh` 里可选产出；
- 内存 Linux 口径（RSS / `/proc/<pid>/status`，不用 macOS 的
  `footprint` / `sample`）是 `--linux` 的**后续项**，Phase 1 未实现：
  现有内存采样在 Linux 上采不到会记 `n/a`，不编数字；
- 启动计时沿用现有外部口径（进程启动到窗口出现 + 应用内埋点），
  首次 Linux 实测时验证窗口出现检测在 Linux 下是否可用。

```sh
./scripts/bench_gpui.sh --linux   # Linux：构建 + 启动/内存 + .tar.xz 体积
```

## 6. 验收清单（Wayland 与 X11 各跑一遍）

- [ ] `cargo build -p flint-app --release` 通过；`flint` 可启动、
      打开文件 / 目录 / 空草稿；
- [ ] `cargo test -p flint-core` 与 `cargo test -p flint-app` 全绿；
- [ ] 热启动 ≤ 220 ms、10 Tab 内存 ≤ 50 MB、`.tar.xz` ≤ 11 MiB
      （`bench_gpui.sh --linux` 实测回填；其中内存 RSS 采样是
      Phase 1 之后的后续项，首次实测前先落地采样再报数）；
- [ ] 等宽字体：候选 DejaVu Sans Mono → Noto Sans Mono →
      Liberation Mono → Ubuntu Mono；缺失字体时代码、Diff 行号、
      拓扑泳道与 Blame 列不得错位（`platform::mono_font_families()`）；
- [ ] `Ctrl+O` 文件选择器：依赖 `xdg-desktop-portal`，无 portal
      时行为明确（报错而非静默无反应）；
- [ ] 中文输入法 Fcitx5 / IBus：在 Input / Textarea / Editor 三处
      各打一遍（人工验收，无法自动化）；
- [ ] Vulkan / wgpu 可用；无独显 / 纯核显环境不崩溃；
- [ ] inotify watch 上限：大仓库打开时不因 watch 数耗尽而失败，
      失败时有明确提示；
- [ ] WM 快捷键冲突：`Ctrl+O` / `Ctrl+P` 等在常见 WM（GNOME / KDE /
      Sway / Hyprland）下不被系统抢占或有替代方案；
- [ ] 桌面入口：点击图标启动、任务栏显示 FlintEdit 图标而非占位图标
      （app_id 三处一致的直接验证）。

## 7. CI：ubuntu-22.04 停止支持

JetGit Linux CI 固定 ubuntu-22.04（glibc 2.35），但该镜像将于
**2027-04-17 完全停止支持**。FlintEdit 接 CI 时须先定迁移方案，
三选一（Phase 4 发布前决策，不在 Phase 1 定）：

1. glibc 2.35 容器内构建（保旧版兼容，CI 复杂度最高）；
2. 改 ubuntu-24.04（放弃 Ubuntu 22.04 / Debian 12 旧版兼容）；
3. musl 静态构建（兼容面最广，GPUI/wgpu 动态库依赖需验证）。

## 8. 验证分工：Linux 与 macOS 分开写

| 项 | Linux | macOS |
| :--- | :--- | :--- |
| `cargo test -p flint-core` / `-p flint-app` | 本机 Linux 环境可验证（需装 Rust 工具链） | 实机验证 |
| `cargo build -p flint-app --release` / `flint` 运行 | 本机 Linux 环境可验证 | 实机验证 |
| `bench_gpui.sh --linux`（.tar.xz 门禁） | 本机 Linux 环境可验证 | — |
| `bench_gpui.sh`（`.dmg` 门禁、热启动、10 Tab 内存） | — | 实机验证 |
| Overlay 顶栏 / 红绿灯 / 毛玻璃探针 | —（macOS 专属） | 实机验证 |

**Phase 1 的诚实记录（2026-12-11）：** 本机 Linux VM 无 cargo /
rustc / rustup（`cargo: command not found`，`~/.cargo` 不存在），
且 Phase 1 工作方式禁止运行任何构建/测试脚本，因此 **Linux 构建
与测试在本轮均未跑出**——上面“可验证”指环境能力，不是指已验证。
待装好工具链后按 §6 清单逐项跑并回填；macOS 探针仍待实机。
