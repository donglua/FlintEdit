# FlintEdit Linux 兼容说明

> 定位：**macOS 优先、Linux 为一等兼容目标，不是事后移植。**
> FlintEdit 是纯 Rust GPUI 壳，同一套 `flint-core` / `flint-app`
> 在 Linux x86_64 上可直接构建运行；RFC-001 原文只写 macOS，
> 本文件是 Linux 修正说明，与 RFC-001 附录 A 对应。
> 状态更新：2026-12-13。Linux 构建、测试、GUI 与打包已实测
> （见 §6、§8）；Wayland / X11 桌面验收清单尚未跑，未验证项
> 在文中明确标注，不写成已完成。

## 1. 目标平台

| 项 | 目标 |
| :--- | :--- |
| 架构 | Linux x86_64（首批；aarch64 随打包脚本架构分支预留，未验证） |
| 会话 | Wayland 与 X11 双会话，各跑一遍验收（未验证，见 §6） |
| glibc | ≥ 2.35（Ubuntu 22.04 / Debian 12+） |
| 渲染后端 | `gpui-pre-linux`（默认同时启用 wayland 与 x11）+ Vulkan / wgpu |
| 二进制 / CLI | 与 macOS 一致：`FlintEdit` / `flint`（不改名） |
| app_id | `io.github.donglua.flintedit`（三处逐字一致，见 §4） |
| 快捷键 | Linux 用 `Ctrl`（如 `Ctrl+N` 新建窗口、`Ctrl+Shift+V` 切换 Markdown 模式），macOS 用 `Cmd`；代码以 `Modifiers::primary` 判断，界面文案按平台显示 `Ctrl+` / `⌘`。NavRail 不显示快捷键小字，菜单保留快捷键标注 |

## 2. 平台分支：什么是 macOS 专属

以下只在 macOS 上启用，**不得把 macOS 假设写进通用 `ui_kit`**：

- Overlay 顶栏 / 红绿灯（traffic lights）/ 顶栏左侧 80px 留白 / 毛玻璃（`Blurred`）；
- 原生菜单栏（仅 macOS 装）。

Linux 用原生标题栏与窗口控件（合成器自带关闭/最大化/最小化），
顶部另有一条 40px chrome 条承载分支胶囊与标签入口；
`WindowOptions.app_id` 照常设置（Wayland 靠它关联图标与任务栏分组）。

平台无关、两端共用的部分：`ui_kit` 的主题（`theme.rs` 双轨色板，
默认跟随系统，深浅两套）、图标（`icons.rs` 的 `FlintIcons` +
`AppAssets`）、原语（`components/`）、`flint-core` 全部逻辑
（含零依赖 Markdown 解析器，Source / Split / Preview 三模式已在
Linux 深浅主题下截图验证；图片只画占位不加载、链接不可点击、
非完整 CommonMark）。平台分支只存在于 `platform/`（修饰键、
等宽字体候选、文件管理器打开方式）与开窗路径。

## 3. 依赖与构建

系统开发库（需预装；`libxkbcommon-x11-dev` 与 Mesa 软件渲染
驱动为实机验证后补入，缺前者链接失败、缺后者无 GPU 时窗口
不出现，见下）：

```sh
# Debian / Ubuntu
sudo apt install libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libdbus-1-dev \
  libssl-dev libvulkan-dev mesa-vulkan-drivers libgl1-mesa-dri
```

> **运行时 GPU 依赖（2026-12-11 实机发现）：** FlintEdit
> 的渲染走 wgpu / Vulkan，运行时必须能找到 GPU 适配器。无 GPU 的
> VM / 容器里如果没装 Mesa 软件渲染驱动（`mesa-vulkan-drivers`
> 含 lavapipe 软件 Vulkan、`libgl1-mesa-dri`），wgpu 初始化会
> **无声挂死**：进程活着、窗口永远不出来、stderr 没有任何日志，
> 前台跑也无输出。补装这两个包后窗口立刻正常出现。真 GPU
> 环境一般自带厂商驱动，不受影响；纯 SSH 无图形会话起不来 GUI
> 是另一回事，属预期行为。

构建与测试（已在 Linux 实测，见 §8）：

```sh
cargo build -p flint-app --release        # 完整应用
cargo test -p flint-core                   # 内核快速验证（flint-core 零 GUI 依赖）
cargo test -p flint-app                    # 含 ui_kit 的 WCAG AA 与原语单测
```

最近一次全量结果（2026-12-12，Markdown 预览落地后）：
`flint-core` 254 passed、`flint-app` 411 passed（另有 1 个
符号索引计时断言在高负载下抖动，单跑通过）。

## 4. 打包：`scripts/package_linux.sh` + 桌面入口

```sh
bash scripts/package_linux.sh [--version <v>] [--skip-appimage]
# 产出：release-assets/FlintEdit-<ver>-linux-<arch>.tar.xz（xz -6 压缩，解包需 xz）
#   内容：flint / io.github.donglua.flintedit.desktop / flint.png / install.sh
# AppImage 仅在装有 appimagetool 时额外生成（未验证）。
```

仓库内脚本不带可执行位时用 `bash scripts/...` 运行，不要依赖
`./scripts/...`。打包已实测：`.tar.xz` 10.27 MiB ≤ 11 MiB
门禁，包内容完整（2026-12-12）。

`install.sh` 装到用户目录（无需 sudo）：

- `~/.local/bin/flint`
- `~/.local/share/icons/hicolor/128x128/apps/flint.png`
- `~/.local/share/applications/io.github.donglua.flintedit.desktop`

`install.sh` 的真实安装（装后从桌面启动、任务栏图标显示）
**未验证**，见 §6。

### app_id 三处逐字一致

`io.github.donglua.flintedit` 必须在以下三处**逐字一致**
（2026-12-11 定稿，替代 RFC 示例的 `com.donglua.flintedit`）：

1. `crates/flint-app/src/main.rs` 的 `APP_ID`；
2. `packaging/linux/io.github.donglua.flintedit.desktop` 的**文件名**；
3. 同一 `.desktop` 文件里的 `StartupWMClass`。

macOS Bundle ID 同样用此值（仓库里目前没有 `packaging/macos/Info.plist`，
将来加 macOS 打包时必须用同一值，不要另起一个）。

### 应用图标

图标已入仓：`assets/icons/icon.svg`、`assets/icons/icon-1024.png`、
`assets/icons/128x128.png`，以及 `packaging/linux/hicolor/`
各尺寸 PNG 与 `scalable/apps/flintedit.svg`。打包脚本要求的
`assets/icons/128x128.png` 已存在，不再是待办。

## 5. 性能门禁：Linux 实测

`scripts/bench_gpui.sh --linux` 已落地并实测（启动计时用
xdotool 轮询窗口出现 + 应用内埋点，内存用 Linux PSS 口径，
不用 macOS 的 `footprint` / `sample`）。包体门禁按平台重定
（2026-12-12 定稿，RFC-001 附录 H）：macOS `.dmg` ≤ 11 MiB，
Linux `.tar.xz` ≤ 11 MiB；双平台 < 8.5 MB 是语法包之前的
基线、两平台都已超，已 superseded。AppImage 体积暂不设门禁。

Linux 实测（2026-12-11/12，无 GPU VM、Mesa lavapipe 软件
渲染，详见 `docs/BENCHMARKS.md` 第十一节）：

| 项 | 门禁 | 实测 | 判定 |
| :--- | :--- | :--- | :--- |
| 热启动 `first_render_done`（warm 均值） | ≤ 220 ms | 115 ms | ✅ 通过（VM 参考值） |
| 10 Tab 稳态内存（PSS） | ≤ 50 MB | 132 MB（含约 40 MB 软件渲染栈） | ❌ 未通过，真 GPU 机器待复测，门禁口径暂不动 |
| Release `.tar.xz` | ≤ 11 MiB | 10.27 MiB | ✅ 通过（硬数字，与环境无关） |

```sh
bash scripts/bench_gpui.sh --linux   # Linux：构建 + 启动/内存 + .tar.xz 体积
```

## 6. 验收清单（Wayland 与 X11 各跑一遍）

已验证（Linux，Xvfb + Mesa lavapipe 软件渲染环境）：

- [x] `cargo build -p flint-app` 通过；`flint` 可启动、
      打开文件 / 目录 / 空草稿；`Ctrl+N` 新建空窗口、
      无参数启动回退当前目录（GUI 截图验证）；
- [x] `cargo test -p flint-core`（254 passed）与
      `cargo test -p flint-app`（411 passed）全绿
      （1 个计时断言高负载抖动，单跑通过）；
- [x] 热启动 115 ms ≤ 220 ms（VM 参考值）、`.tar.xz`
      10.27 MiB ≤ 11 MiB（`bench_gpui.sh --linux` 与
      `package_linux.sh` 实测）；
- [x] Markdown Source / Split / Preview 三模式深浅主题
      截图验证，Split 编辑实时刷新；
- [x] app_id 三处逐字一致（代码与桌面文件核对）。

未验证 / 未通过：

- [ ] 10 Tab 内存 ≤ 50 MB：VM 实测 132 MB PSS **未通过**，
      真 GPU 机器待复测；
- [ ] 两个仓库窗口退出 → 无参数重启恢复的完整 GUI 循环复验
      （恢复列表、展开目录与左栏面板已有单测，`Ctrl+N` 与
      退出落盘已 GUI 验证）；
- [ ] 等宽字体：候选 DejaVu Sans Mono → Noto Sans Mono →
      Liberation Mono → Ubuntu Mono；缺失字体时代码、Diff 行号、
      拓扑泳道与 Blame 列不得错位（`platform::mono_font_families()`）；
- [ ] `Ctrl+O` 文件选择器：依赖 `xdg-desktop-portal`，无 portal
      时行为明确（报错而非静默无反应）；
- [ ] 中文输入法 Fcitx5 / IBus：在 Input / Textarea / Editor 三处
      各打一遍（人工验收，无法自动化）；
- [ ] Vulkan / wgpu 在真 GPU / 纯核显环境可用、不崩溃
      （目前只在 lavapipe 软件渲染下验证）；
- [ ] inotify watch 上限：大仓库打开时不因 watch 数耗尽而失败，
      失败时有明确提示；
- [ ] WM 快捷键冲突：`Ctrl+O` / `Ctrl+P` 等在常见 WM（GNOME / KDE /
      Sway / Hyprland）下不被系统抢占或有替代方案；
- [ ] 桌面入口与 `install.sh` 真实安装：点击图标启动、任务栏
      显示 FlintEdit 图标而非占位图标（app_id 三处一致的直接验证）；
- [ ] Wayland 与 X11 真实桌面会话各跑一遍（目前 GUI 验证在
      Xvfb 虚拟显示下完成，不等于桌面会话验收）。

## 7. CI：已接入构建与测试，发布 glibc 方案待决策

`.github/workflows/ci.yml` 在 push 与 pull_request 到 main 时
运行两个 job：Linux（ubuntu-24.04，依赖清单与 §3 一致）与
macOS（macos-latest），均执行
`cargo build --workspace --locked` 与
`cargo test --workspace --locked`，工具链由
`rust-toolchain.toml` 决定。CI 只做构建与测试，不产出发布包；
macOS GUI、IME 与打包不在 CI 范围内，仍待实机验证。

仓库使用 SHA-256 对象格式（提交 SHA 为 64 位十六进制）。
`actions/checkout` 以 SHA-1 初始化本地仓库，拉取时会报
`mismatched algorithms: client sha1; server sha256`，因此
workflow 不使用该 action，改为显式
`git init --object-format=sha256` 后按触发 ref 拉取并检出
`FETCH_HEAD`；访问令牌经 HTTP extraheader 传递，不写入
remote URL 配置。本地克隆需 git 2.40 或更新版本。

Linux CI 镜像的 glibc 高于发布兼容口径（2.35），CI 产物不得
用作发布包。发布构建固定 glibc 2.35 口径时常用 ubuntu-22.04
镜像，但该镜像将于 **2027-04-17 完全停止支持**。发布构建的
迁移方案三选一（尚未决策）：

1. glibc 2.35 容器内构建（保旧版兼容，复杂度最高）；
2. 改 ubuntu-24.04（放弃 Ubuntu 22.04 / Debian 12 旧版兼容）；
3. musl 静态构建（兼容面最广，GPUI/wgpu 动态库依赖需验证）。

## 8. 验证分工：Linux 已验证与未验证、macOS 待实机

| 项 | Linux | macOS |
| :--- | :--- | :--- |
| `cargo test -p flint-core` / `-p flint-app` | ✅ 已验证（254 / 411 passed） | 未验证，待实机 |
| `cargo build -p flint-app` / `flint` 运行、GUI | ✅ 已验证（Xvfb + lavapipe 截图） | 未验证，待实机 |
| `package_linux.sh` `.tar.xz` 门禁 | ✅ 已验证（10.27 MiB） | — |
| `bench_gpui.sh --linux` 热启动 / 内存 | 热启动 ✅ 115 ms（VM 参考）；内存 ❌ 132 MB PSS 未通过，待真 GPU 复测 | — |
| `bench_gpui.sh`（`.dmg` 门禁、热启动、10 Tab 内存） | — | 未验证，待实机（仓内尚无 Info.plist 与 macOS 打包脚本） |
| Wayland / X11 桌面验收清单（§6 未勾项） | 未验证 | — |
| Overlay 顶栏 / 红绿灯 / 毛玻璃探针 | —（macOS 专属） | 未验证，待实机；毛玻璃默认不开 |

**记录（2026-12-13）：** Linux 构建、测试、GUI 与打包已在
instabox 机器与本机 Linux（Xvfb + Mesa lavapipe）实测，数字
见 §3、§5、§6。仍未验证的是 Wayland / X11 真实桌面会话
验收、`install.sh` 真实安装、真 GPU 内存复测，以及 macOS
整体。v0.1.0 未发布、未打标签。
