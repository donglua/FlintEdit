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

## v0.2：AI 辅助（已定方向，未实现）

范围：AI 配置 + AI Commit Message 两件，复用现有 Settings
模态与 Commit 面板。代码解释、重构建议等扩展位只预留接口
边界，不在本版本实现（见非目标）。

### AI 配置（Settings）

- 形态：多模型档案（profile）列表，档案字段为名称、provider
  类型、base URL、model，以及可选的 temperature、max tokens、
  请求超时。Commit 动作有默认档案，生成时可临时切换。
- Provider 类型按线协议分三类：OpenAI 兼容（Chat Completions，
  覆盖 OpenAI 及兼容端点、本地运行时如 Ollama）、Anthropic
  （Messages）、Gemini（generateContent）。预设只预填 base URL
  与 model 示例值，选预设后字段仍可改；自定义端点走 OpenAI
  兼容协议。本地运行时允许空 API key。
- 模型列表：提供「拉取模型」动作（各协议的 models 端点），
  失败时保留手填，不阻塞保存。
- API key 存储：优先系统钥匙串（macOS Keychain、Linux Secret
  Service），`settings.json` 只存档案元数据与钥匙串引用，
  不落明文。取舍：钥匙串不可用（无 Secret Service 的 Linux
  环境）时降级为配置文件存储，但必须满足三条——文件权限
  `0600`、界面明确提示明文存储风险、提供一键清除。界面永不
  回显完整 key，只显示掩码预览；编辑档案时 key 语义为
  保持 / 替换 / 清除三态，空输入不等于清除。
- 未配置档案时，AI 入口点击后引导到 Settings 的 AI 区，
  不弹错误框。

### AI Commit Message

- 入口：Commit 面板消息输入框旁的生成按钮；无暂存变更时
  禁用并说明原因。
- 输入：staged diff（index vs HEAD）为唯一变更来源，与三视图
  Diff 的 Staged 口径一致。diff 超出预算时按文件截断并在
  提示中声明截断，不静默丢弃；二进制与生成文件只列文件名。
  可选附带最近若干条提交标题作风格参考，条数可配置。
- 输出：默认 Conventional Commits 格式（type/scope/subject +
  必要时 body），可在设置中关闭；语言选项 Auto / 中文 /
  English，Auto 按最近提交标题语言推断。自定义补充指令
  （项目约定）可配置，拼入系统提示。
- 交互：流式生成，文本逐段填入输入框；生成中可取消，
  取消保留已生成部分并可撤销回生成前内容；生成结果只是
  草稿，用户编辑后照常提交，不自动 commit / push。
- 失败降级：网络错误、鉴权失败、限流、超时、空响应分别
  给出可读提示并保留原输入内容；不重试自动重发（避免重复
  计费），用户手动重试。协议层错误不暴露原始响应体中的
  敏感字段。

### 后续扩展位（接口边界，非本版本功能）

- AI 调用收敛为单一服务层：档案解析、协议适配、流式事件、
  取消令牌四件事，后续功能（变更审查、代码解释、重构建议）
  复用同一层，不各自接 HTTP。
- 审查类功能（提交前 AI Review）与 Commit 共用档案与默认
  档案机制，是否进 v0.2 后续里程碑按审计缺口再定。

### 非目标

- 不做代码补全 / 内联建议、不做聊天面板、不做 Agent 执行
  （改文件、跑命令）；AI 只生成文本草稿，落盘动作始终由
  用户触发。
- 不内置任何厂商 key，不代收费用；请求直连用户配置的端点，
  无中间服务。发送内容仅限上述 diff 与提交标题，界面需明示
  「生成将把暂存 diff 发送到所配置端点」。

### 体积与依赖影响（估算，里程碑 0 实测确认）

- HTTP 客户端选型：`reqwest`（关默认特性，`rustls-tls` +
  `json` + `stream`）为候选，生态成熟、流式与代理支持齐全；
  代价是依赖树增量最大（hyper、tokio 运行时等）。轻量备选
  `ureq`（同步阻塞，需自建线程 + 通道做流式与取消）或
  `minreq`（体积最小，流式与 TLS 能力需核对）。三者里程碑 0
  以双平台打包体积实测定版，门禁不变（≤ 11 MiB）；若
  reqwest 超限，优先切 ureq 而非放宽门禁。
- 钥匙串访问：`keyring` crate 覆盖 macOS Keychain 与 Linux
  Secret Service，增量为平台绑定层；与 HTTP 选型一并实测。
- 运行时：AI 模块懒初始化，未配置档案时零网络、零常驻
  线程，不影响热启动与内存门禁口径；请求在后台任务执行，
  不阻塞 UI 线程。

### 里程碑拆分

0. **探针**：HTTP 客户端与钥匙串 crate 双平台体积实测并定版；
   三种协议各打通一次流式请求（可用本地兼容端点验证）。
1. **配置**：Settings AI 区（档案增删改、预设、拉取模型、
   key 掩码与三态编辑、钥匙串存储与降级提示）。
2. **AI Commit**：生成 / 流式 / 取消 / 撤销、语言与格式选项、
   diff 截断策略、失败降级提示。验收：真实仓库暂存变更
   生成可用草稿，断网与错 key 场景提示正确。
3. **收尾**：包体积与内存门禁复测、审计文档与 CHANGELOG
   同步，纳入 v0.2 发布判定。
