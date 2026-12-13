# Roadmap

版本规划与已定方向的记录。已落地内容见 `CHANGELOG.md`，架构决策见
`docs/rfcs/001-bootstrap-and-ui-architecture.md`（RFC-001）。

## v0.1.0（进行中，未发布）

- 轻量原生编辑器 + Git 工作台：文件树、编辑、Diff、提交流、
  Git Log 底部面板、Markdown 预览、图片查看。
- 发布门禁：功能对齐审计（`docs/FEATURE_AUDIT.md`）无必须修复项，
  macOS / Linux 实机验证通过，包体积双平台 ≤ 11 MiB
  （macOS `.dmg`、Linux `.tar.xz`，RFC-001 附录 H）。

## v0.2：内置终端（已定方向，未实现）

### 形态

- 底部面板，与 Git Log 同级页签（Git Log / Terminal），复用现有
  底部抽屉的高度拖拽与显隐机制；同一时刻只展开一个页签。
- 多终端页签：面板内横向页签条，新建 / 关闭 / 切换；关闭运行中
  进程的页签需确认。页签标题取 shell 名或当前目录名，可被
  OSC 标题序列覆盖。
- 快捷键：`Ctrl+\`` 切换面板显隐（macOS 同样用 `Ctrl+\``，与主流
  编辑器一致，不占用 `Cmd` 组合）；新建终端 `Ctrl+Shift+\``；
  面板内页签切换与关闭沿用 Tab 规则（`Cmd/Ctrl+W` 关当前终端页签，
  最后一个页签关闭后收起面板）。
- 工作目录：新建终端默认在当前仓库根目录启动；无仓库窗口用
  用户主目录。仓库切换不改变已运行终端的工作目录。
- 字体与主题：等宽字体与编辑器字号走现有设置（`settings.json`），
  ANSI 16 色与前景 / 背景 / 光标色从主题 token 派生，深浅主题
  切换实时生效；不新增独立的终端配色设置。
- Shell 选择：macOS / Linux 读 `$SHELL`，缺失时回退 `/bin/zsh`
  （macOS）/ `/bin/bash`（Linux）；以登录 shell 方式启动。
  环境变量注入 `TERM=xterm-256color`、`COLORTERM=truecolor`。
- 基础交互：文本选择与复制、粘贴、滚动回看（scrollback 上限
  默认 10000 行）、窗口尺寸变化同步 PTY 行列、进程退出后保留
  输出并提示重启。链接识别与点击打开列入后续里程碑。

### 选型

终端由三层组成：PTY（伪终端与子进程）、VT 模拟（转义序列解析
与屏幕网格）、渲染与输入编码（GPUI 侧自研）。候选对比
（版本为 2026-12-13 核对时 crates.io 最新版）：

| 候选 | 覆盖层 | 许可 | 维护状态 | 备注 |
|---|---|---|---|---|
| `alacritty_terminal` 0.26.0 | VT 模拟 + PTY（`tty` / `event_loop` 模块） | Apache-2.0 | 活跃，2026-04 发版 | 网格、scrollback、alternate screen、damage 跟踪齐全；Zed 终端基于其分叉版，上游版可直接依赖。键盘 / 鼠标编码不在 crate 内，需自研 |
| `portable-pty` 0.9.0 + `vt100` 0.18.1 | PTY / VT 模拟分开 | MIT / MIT | portable-pty 2025-02 发版（wezterm 仓库内持续维护）；vt100 2026-10 发版 | 组合更轻：vt100 依赖面小（`vte` 等数个 crate），但无 damage 跟踪、模式覆盖弱于 alacritty_terminal，渲染需整屏 diff |
| `termwiz` 0.23（wezterm） | VT 解析 + Surface 模型 | MIT | 2025-03 发版 | 只有解析与表面模型，无现成网格应用层，自研量最大，不采用 |
| Zed `terminal` / `terminal_view` | 全栈 | GPL-3.0-or-later | 活跃 | workspace 内部 crate，未发布 crates.io 且与 Zed 设置 / 主题耦合；许可与本项目双许可不兼容，只作架构参考，不引入代码 |

结论：主选 `alacritty_terminal` 上游版，一套依赖覆盖 PTY 与
VT 模拟，damage 跟踪支撑增量渲染；不使用 Zed 分叉版，避免
分叉维护与许可问题。备选 `portable-pty` + `vt100`，在里程碑 0
探针实测包体积超门禁时启用。两条路线渲染与输入编码均为自研，
切换成本集中在会话层接口之后。

### 体积与内存影响（估算，里程碑 0 实测确认）

- 包体积：`alacritty_terminal` 及其依赖（`vte`、`unicode-width`
  等，部分已在现有依赖树中）预计增加数百 KiB 量级压缩体积；
  门禁不变（双平台 ≤ 11 MiB），探针阶段双平台打包实测，
  超限则切备选组合或裁剪 scrollback / 功能面。
- 内存：终端懒初始化，未打开面板时零常驻成本，不影响热启动
  与 10 Tab 内存门禁口径。单个终端 scrollback 10000 行 ×
  约 200 列的网格估算为数 MiB 量级，多页签线性叠加；上限
  可在设置中调整，默认值在里程碑 2 按实测确定。
- 启动：PTY 与 shell 进程只在首次打开面板时创建，不进入
  首帧路径。

### 里程碑拆分

0. **探针**：最小会话层（spawn shell、读写字节、resize、退出
   回收）在 Linux 跑通；双平台打包体积实测，定版选型；
   键盘编码（方向键、功能键、修饰组合、IME 提交）方案验证。
1. **单终端 MVP**：底部面板页签接入、网格渲染（damage 增量）、
   输入编码、选择复制 / 粘贴、scrollback 滚动、主题与字号
   跟随设置、`Ctrl+\`` 切换。验收：常用 shell 与全屏程序
   （如 `vim`、`top`、`less`）可用，macOS / Linux 实机各一遍。
2. **多页签与打磨**：多终端页签、新建 / 关闭确认、标题同步、
   进程退出提示与重启、链接识别点击、scrollback 上限设置。
3. **收尾**：性能复测（大输出吞吐、面板开关不掉帧）、包体积
   与内存门禁复测、审计文档与 CHANGELOG 同步，纳入 v0.2
   发布判定。

### 非目标

- 不做任务系统 / 运行配置 / 调试集成；终端只提供 shell 会话。
- 不做分屏（split pane）；多会话用页签表达，后续版本再评估。
- 不支持 Windows（与项目平台范围一致）；PTY 选型保留跨平台
  能力不等于承诺支持。
