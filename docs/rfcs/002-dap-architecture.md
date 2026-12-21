# RFC-002：FlintEdit 通用调试架构（`flint-dap`）规划

| 字段 | 内容 |
| :--- | :--- |
| **项目名称** | **FlintEdit**（仓库：`donglua/FlintEdit`，CLI：`flint`） |
| **状态** | **Proposed / 草案** |
| **创建日期** | 2026-12-21 |
| **基线提交** | `ed10b762bdda94ab30e6b8f98f2cf5041e4ea04cf8f22a7cf0059e039c7cfcac`（`origin/main`） |
| **相关文档** | `docs/rfcs/001-bootstrap-and-ui-architecture.md`（架构与 crate 边界、附录 H 包体门禁）；注：`docs/BENCHMARKS.md` 中既有 `RFC-003`（启动埋点与双后端 A/B）与 `RFC-004`（语法扩展包体账本）引用指向未入仓的历史草案编号，本文使用 `docs/rfcs/` 实际下一个空闲编号 `002` |
| **目标平台** | macOS 与 Linux（与 `RFC-001` 附录 A 保持一致） |
| **性能与包体预算** | 对齐 `RFC-001` 附录 H：macOS `.dmg` `≤ 11 MiB`、Linux `.tar.xz` `≤ 11 MiB`（旧 `BENCHMARKS.md` 第一至十节的 `≤ 15 MB` 仅作历史记录）；热启动 `≤ 220 ms`、10 Tab 内存 `≤ 50 MB` 不变；未启动调试会话时必须**零启动开销** |

## 1. 目标与非目标

本文定义 `FlintEdit` 中**与具体编程语言完全解耦**的 Debug Adapter Protocol（DAP）核心架构与分阶段落地路线。所有规范性契约仅依赖标准 DAP 协议语义与进程/套接字传输，不与任何特定语言、运行时或平台工具链绑定。

### 1.1 目标

1. **Attach-first 的最小可行闭环（Phase 1）**：优先支持连接已运行的外部调试目标或外部 DAP 适配器，完成断点同步、单步控制（继续 / 步过 / 步入 / 步出）、暂停 / 终止以及调用栈与变量检查。
2. **协议内核与 UI 壳严格解耦**：新增独立 crate `crates/flint-dap/` 承载纯协议编解码、传输层、会话状态机与断点/适配器模型，使其可脱离 GPUI 独立编译与单测。
3. **声明式扩展而非代码耦合**：通过配置文件清单（用户级与项目级 TOML）接入任意符合 DAP 的外部调试适配器，支持前置准备与退出清理 hook，避免每新增一种语言就修改核心代码。
4. **确定性生命周期与零泄漏**：任何取消、关窗、切换会话或适配器异常退出路径，均须经由统一清理流程完成代际隔离、请求丢弃、连接关闭与子进程回收。

### 1.2 非目标

1. **不内置任何语言运行时或调试引擎**：不在 `FlintEdit` 仓库内打包 JVM、Python、LLDB、GDB 或特定语言的字节码/符号解析器。
2. **不提前引入 WASM / JS 动态插件系统**：当前阶段不设计运行时插件宿主、沙箱 API 或插件市场；外部能力仅通过独立进程与标准 DAP 通信。
3. **不在 Phase 1 承诺全量 IDE 级调试功能**：表达式求值 REPL、条件断点/日志点、数据断点、内存视图、多线程并发时间线与远程 SSH 隧道均延后至后续阶段按需评估。
4. **不改变编辑器非调试场景下的启动与内存基线**：未发起调试会话前，不扫描适配器目录、不校验外部可执行文件、不建立网络连接，也不拉起任何子进程。

## 2. Crate 分层与架构硬约束

### 2.1 Workspace 布局演进

在 `RFC-001 §2.1` 既有 `crates/flint-core/` 与 `crates/flint-app/` 基础上，新增 `crates/flint-dap/`（暂不加入根 `Cargo.toml` 的 `default-members` 或仅在需要时按 feature 启用，确保常规 `flint-core` 构建路径保持精简）：

```text
crates/
├── flint-core/                # 既有：文本 / 编码 / 搜索 / 文件树 + Git 内核
├── flint-dap/                 # 新增：纯 DAP 协议、传输、会话状态机与清单解析（零 GUI 依赖）
│   └── src/
│       ├── lib.rs             # 对外稳定门面与错误类型
│       ├── protocol.rs        # DAP 帧编解码（Content-Length）与核心消息类型
│       ├── transport.rs       # stdio / TCP 传输抽象与超时/取消通道
│       ├── session.rs         # 会话状态机、seq/pending_requests 与代际隔离
│       ├── breakpoints.rs     # 规范化路径、行号映射与 verified 回写模型
│       ├── inspect.rs         # 懒加载 stackTrace / scopes / variables 缓存模型
│       └── manifest.rs        # 声明式 Adapter 清单与前置/清理 hook 定义
└── flint-app/                 # 既有：GPUI 壳
    └── src/
        ├── ui_kit/            # 严禁依赖 flint-core / flint-dap 业务类型
        ├── workbench/         # DebugController：持有会话句柄、桥接异步事件与代际校验
        └── views/             # DebugPanel / 断点槽 / 变量树（仅经 ui_kit 消费组件）
```

### 2.2 硬约束（对齐 `RFC-001 §2.2`）

1. **`crates/flint-dap/` 零 GPUI 与 `flint-app` 依赖**：严禁引入 `gpui*`、`flint-app` 或任何窗口/剪贴板/主题库；内部状态与事件通过纯 Rust 类型与 channel/callback 向外投递，确保 `cargo test -p flint-dap` 可在无图形环境下独立运行。
2. **`ui_kit` 防腐边界不变**：`crates/flint-app/src/ui_kit/` 严禁 `use` 任何 `flint-dap` 业务类型（如会话状态、栈帧、断点结构体）；通用树节点、图标、徽章与面板原语由 `ui_kit` 提供，调试语义映射停留在 `workbench/` 与 `views/`。
3. **`workbench/` 与 `views/` 不绕过 `ui_kit`**：继续遵守 `RFC-001 §2.2` 第 3 条，调试 UI 视图不得直接 `use gpui_kit::...`。
4. **控制依赖体积与可选集成**：`flint-app` 可通过 Cargo feature（例如 `dap`）控制调试模块开关；仅复用根 Workspace 已有或极轻量的序列化/传输依赖，不引入重型异步运行时。

## 3. 包体增量预算与零启动开销

### 3.1 包体增量预算

| 指标 | 基线门禁（`RFC-001` 附录 H） | `flint-dap` 允许增量 | 说明 |
| :--- | :--- | :--- | :--- |
| macOS `.dmg` | `≤ 11 MiB` | 净增目标 `≤ 300 KiB` | 仅包含纯协议、传输与轻量状态机代码，不打包适配器二进制 |
| Linux `.tar.xz`（`xz -6`） | `≤ 11 MiB` | 净增目标 `≤ 300 KiB` | 同上；总包体仍须通过 `scripts/bench_gpui.sh --linux` 门禁 |
| 热启动耗时 | `≤ 220 ms` | `0 ms`（回归容忍在测量噪声内） | 启动阶段不初始化 `flint-dap` 运行时、不读取清单文件 |
| 10 Tab 内存 | `≤ 50 MB` | `0 MB`（无活跃会话时） | 仅在用户显式打开调试面板或发起会话时分配状态 |

### 3.2 零启动开销原则

1. 应用冷/热启动期间不执行任何外部进程探测（如 `which`、版本号查询或端口扫描）。
2. `DebugController` 采用惰性初始化：无活跃调试会话且未打开调试视图时，不注册后台轮询任务、不持有文件监听句柄、不驻留大块缓存。
3. 若最终在 `flint-app` 启用 `dap` 导致任意平台逼近 `11 MiB` 门禁，须参照 `Cargo.toml` 现有 `[profile.release.package.*]` 策略对非热路径 crate 配置 `opt-level = "z"`，或在默认发行配置外评估按需启用。

## 4. Transport 与 DAP 帧协议

### 4.1 传输层抽象

`crates/flint-dap/src/transport.rs` 定义统一双向字节流抽象，屏蔽底层通道差异：

- **`stdio` 传输**：用于由 `FlintEdit` 按适配器清单拉起的子进程（`stdin` 写入请求，`stdout` 读取响应/事件，`stderr` 独立异步采集并限制环形缓冲区大小，避免管道阻塞导致子进程卡死）。
- **`TCP` 传输**：用于连接已运行的远程或本地 DAP 服务端（如 Attach-first 场景下的 `host:port`），支持连接超时与显式关闭。
- **读写分离**：读循环在独立工作线程或异步任务中按帧解包后推送至有界事件通道；写端串行化保证完整帧原子写入，避免多线程交错破坏 `Content-Length` 边界。

### 4.2 `Content-Length` 帧编解码

严格遵循 DAP Base Protocol 规范：

1. 每帧由 ASCII header 区域与 JSON body 组成，header 与 body 之间以 `\r\n\r\n` 分隔。
2. 必选 header：`Content-Length: <n>`（字节数，UTF-8 编码长度）。允许忽略未知 header，但对非法长度、负数、超上限帧（如单帧默认上限 `16 MiB`）与整数溢出必须显式报错并终止损坏连接，禁止静默截断或无限分配内存。
3. EOF 或连接中断时立即向控制层发送明确的传输断开事件，触发会话收尾。

### 4.3 `seq`、`pending_requests`、超时与取消

1. **单调递增 `seq`**：每个出站请求/响应分配严格递增的 `u64` 序列号（从 `1` 开始）。
2. **`pending_requests` 映射表**：以 `seq` 为键保存待匹配响应的通道、命令名与发包时间戳（或截止时间）。
   - 收到 `response` 时按 `request_seq` 移除对应条目并派发结果；找不到条目（如已超时/已取消的迟到响应）直接丢弃，仅记调试日志。
   - 每个请求支持独立超时（例如默认 `10 s`，`initialize`/`attach`/`launch` 等握手请求可单独放宽）；超时后移除表项并返回显式超时错误，不阻塞后续帧处理。
3. **取消语义**：
   - 用户取消单次操作或销毁会话时，立即将本地关联的 `pending_requests` 标为已取消/移除，并按 DAP 规范在适当时机发送可选的 `cancel` 请求或直接进入断开流程。
   - 即使底层适配器仍返回迟到结果，因代际号不匹配或表项已清除，不会覆盖当前 UI 状态。

## 5. 会话状态机、代际隔离与确定性清理

### 5.1 状态机模型

每个调试会话遵循明确的单向收敛状态机：

```text
Idle
  └─> Connecting
        └─> Initializing
              └─> Configured
                    ├─> Running  <──┐
                    │     │         │ (continue / step*)
                    │     ▼         │
                    │   Stopped ────┘
                    │     │
                    └─────┴─> Terminated
```

- **合法转换约束**：
  - `Idle → Connecting`：校验配置/清单，建立 `stdio` 或 `TCP` 连接并执行可选 `pre_launch` hook。
  - `Connecting → Initializing`：发送 `initialize` 请求并等待能力声明（`capabilities`）。
  - `Initializing → Configured`：完成 `attach` 或 `launch`、下发初始断点（`setBreakpoints`），最后发送 `configurationDone`（若适配器声明支持）。
  - `Configured → Running / Stopped`：依据 `stopped` / `continued` 事件与 `attach` 初始行为推进。
  - 任意非终态 → `Terminated`：触发原因包括用户主动停止、关窗、切换新会话、适配器 `terminated`/`exited` 事件、传输错误或握手超时。
- **终态幂等**：进入 `Terminated` 后不得重新回到活跃态；发起新调试必须创建新的会话实例并递增代际号。

### 5.2 `session_id` 与代际隔离（Generation Isolation）

参照 `FlintEdit` 既有异步任务取消模式，所有会话及其异步回调同时绑定：

- **`session_id`**：进程内唯一会话标识，用于日志归因与事件路由。
- **`generation: u64`**：每次启动新会话或主动取消/重置时单调递增。

**隔离规则**：UI 层（`DebugController`）在接收任何来自后台的任务结果、状态转换或 `stopped` 检验结果前，必须校验 `event.session_id == active_session_id && event.generation == active_generation`；不匹配则直接丢弃，严禁回写状态或触发无意义的 `cx.notify()`。

### 5.3 确定性清理（取消 / 关窗 / 切会话）

以下三条路径必须收敛到同一个 `terminate_session()` 清理入口，避免各处散落重复逻辑：

1. 用户点击停止 / 取消按钮。
2. 主窗口或调试面板关闭（含应用退出）。
3. 用户在同一工作区切换到另一个调试会话或目标。

清理步骤按固定顺序执行且幂等：

1. 递增 `generation` 并置取消标记，阻止新请求发出与旧回调回写。
2. 清空所有 `pending_requests`，向调用方返回取消错误。
3. 若传输仍可用，在短超时内（如 `1.5 s`）尝试发送 DAP `disconnect`（按需携带 `terminateDebuggee` 参数）。
4. 关闭传输句柄；若会话由 `FlintEdit` 拉起子进程，按优雅退出 → 超时强制 `kill` + `wait` 回收，防止僵尸进程残留。
5. 若配置了 `post_terminate` / teardown hook，执行有界超时的清理命令，无论成败均将结果记录到调试日志而不阻断状态收敛至 `Terminated`。

## 6. 断点模型与懒加载调试视图

### 6.1 断点模型与路径规范化

1. **规范化文件路径**：断点存储键统一使用规范化绝对路径（`canonicalize` 失败时退回词法归一化路径），并统一分隔符表示，避免同一文件因相对路径、符号链接或大小写差异产生重复记录或匹配失败。
2. **源码行与验证状态**：每条断点记录至少包含 `{ id, normalized_path, line, verified, message, adapter_breakpoint_id }`。
   - 用户编辑增删断点时，若会话处于活跃态，按文件批量发送 `setBreakpoints` 全量快照（符合 DAP 语义）。
   - 收到适配器响应后回写 `verified`、`message` 及可能被修正的实际 `line`，并在编辑器装订线区分「已验证 / 未验证（灰色或警告态）」状态；若适配器返回拒绝原因，通过悬浮提示呈现，不中断会话。
3. **跨会话保留**：断点清单本身归属工作区而非单次会话；会话结束后保留用户断点定义，仅清空临时运行期 `verified` 与 `adapter_breakpoint_id`。

### 6.2 懒加载调试视图（`stopped` 驱动）

为避免在高频单步或大型程序暂停时造成消息风暴与内存暴涨，调试数据严格遵循按需拉取策略：

1. **`Running` 态零轮询**：程序运行时清空或标记旧栈帧/变量为过期，不主动轮询线程或变量状态。
2. **`stopped` 后按级拉取**：
   - 收到 `stopped` 事件后，首先仅请求 `threads` 与当前焦点线程的顶层 `stackTrace`（分页，默认首屏如 `levels: 20`）。
   - 仅当用户选中某一栈帧或默认展开顶帧时，再请求该帧的 `scopes`。
   - 仅当用户展开某个 `scope` 或具备 `variablesReference > 0` 的复合变量节点时，再请求对应 `variables`（支持 `start`/`count` 分页上限，防止超大数组一次性拉爆 UI）。
3. **引用失效隔离**：DAP 中 `variablesReference` 仅在当前 `stopped` 轮次有效；任何 `continue`/`next`/`stepIn`/`stepOut` 或新 `stopped` 事件到达时立即递增暂停轮次（`pause_seq`），丢弃旧轮次的未完成变量拉取响应。

## 7. 声明式 Adapter 清单（草案 Schema）

外部调试适配器通过纯声明式 TOML 文件注册，不绑定具体语言名称或运行时路径。加载优先级建议为：

1. 项目级：`.flint/debug.toml`（随仓库可选提交，覆盖或扩展调试配置）。
2. 用户级：`~/.config/flint/adapters/*.toml`（个人本机适配器安装位置与默认参数）。

> 注：仅在用户打开调试配置或发起调试会话时按需读取，不在应用启动阶段扫描。

### 7.1 适配器定义示例（`~/.config/flint/adapters/<adapter-id>.toml`）

```toml
schema_version = 1

[adapter]
id = "example-dap"              # 唯一适配器标识
display_name = "Example DAP"    # UI 展示名称
transport = "stdio"             # "stdio" | "tcp"

# transport = "stdio" 时使用
command = "example-debug-adapter"
args = ["--stdio"]

# transport = "tcp" 时使用（可由配置覆盖）
host = "127.0.0.1"
port = 0

# 可选：文件扩展名提示，仅用于 UI 推荐排序，不构成核心耦合
file_extensions = ["ex"]

# 可选：默认环境变量
[adapter.env]
# EXAMPLE_LOG = "info"

# 可选：默认超时（毫秒）
[adapter.timeouts]
request_ms = 10000
handshake_ms = 20000
disconnect_ms = 1500
```

### 7.2 项目级调试配置示例（`.flint/debug.toml`）

```toml
schema_version = 1

[[configurations]]
name = "Attach to local target"
adapter = "example-dap"
request = "attach"              # Phase 1: "attach"；Phase 2: "launch"
host = "127.0.0.1"
port = 4711

# 可选：适配器特定透传字段，原样合并进 DAP attach/launch arguments
[configurations.arguments]
# justMyCode = true

# 可选：前置准备与退出清理 hook
[configurations.hooks]
pre_attach = { command = "", args = [], timeout_ms = 15000 }
post_terminate = { command = "", args = [], timeout_ms = 5000 }
```

### 7.3 安全边界

1. 项目级 `.flint/debug.toml` 若包含可执行 `command` 或 `hooks`，首次执行前必须经过用户明确确认，防止克隆不可信仓库后自动执行任意命令。
2. `configurations.arguments` 作为不透明 JSON 对象透传给外部适配器，`flint-dap` 不假设或硬编码其中的语言专属字段。
3. 所有 hook 子进程均设置独立超时与工作目录（默认工作区根目录），并在会话清理阶段统一回收。

## 8. 分阶段路线图与风险 / 测试策略

### 8.1 分阶段路线图

| 阶段 | 核心交付 | 验收标准 |
| :--- | :--- | :--- |
| **Phase 1：通用 Attach MVP** | 新建 `crates/flint-dap/`（`protocol`、`transport`、`session`、`breakpoints`、`inspect`）；支持手动指定 `host:port` 或单个 `stdio` 命令发起 `attach`；`flint-app` 接入最小调试面板、断点槽 `verified` 指示与基础控制按钮 | 脱离 GPUI 的 `cargo test -p flint-dap` 全绿；连接任意标准 mock/外部 DAP 适配器完成断点命中、单步、栈/变量懒加载与 Esc/关窗/停止确定性清理；`bench_gpui.sh` 包体与启动门禁无回归 |
| **Phase 2：声明式 Adapter 与 Launch** | 落地 `manifest.rs`，支持加载 `~/.config/flint/adapters/*.toml` 与 `.flint/debug.toml`；支持 `request = "launch"`、前置/清理 hook 及不可信项目 hook 用户确认 | 新增一种外部 DAP 适配器无需修改任何 Rust 代码；hook 超时/失败可明确报错且不泄漏子进程 |
| **Phase 3：增强体验（可选）** | `stderr` / DAP `output` 日志流视图、调试前可选构建任务触发、多活跃目标/会话快速切换与条件断点评估 | 不破坏 `RFC-001` 包体与零启动开销约束；切换会话严格执行代际隔离与资源回收 |

### 8.2 主要风险与应对

| 风险 | 影响 | 缓解措施 |
| :--- | :--- | :--- |
| 适配器不严格遵守 DAP 顺序或延迟返回响应 | 状态机卡死、旧结果覆盖新界面 | 严格执行 `pending_requests` 超时、`session_id`/`generation` 与 `pause_seq` 双重校验，拒绝非法帧与异常长度 |
| `stderr` 管道未及时消费导致子进程阻塞 | 调试会话假死 | 独立读线程持续排空 `stderr` 并写入有界环形缓冲 |
| `flint-dap` 与依赖推高 `.dmg` / `.tar.xz` 逼近 `11 MiB` | 破坏 `RFC-001` 附录 H 门禁 | 零重型运行时依赖；通过 `opt-level = "z"` 局部优化与 CI 包体检查守门 |
| 不可信仓库的 `.flint/debug.toml` 携带恶意 hook | 本地任意代码执行风险 | 首次运行项目级命令/hook 前强制弹窗确认并展示完整命令与参数 |
| 路径规范化差异（符号链接/大小写） | 断点命中失败或 UI 状态错位 | 统一经 `breakpoints.rs` 规范化路径；同时保留适配器返回的原始位置映射 |

### 8.3 测试策略

1. **纯单元测试（`flint-dap`，无图形依赖）**：
   - `Content-Length` 帧编解码：分片粘包、多帧连续、未知 header、非法/超大/溢出长度、EOF 中断。
   - `seq` / `pending_requests`：乱序响应匹配、迟到响应丢弃、单请求超时、批量取消。
   - 会话状态机：非法状态跳转拒绝、终态幂等、`generation` 不匹配回调拦截、重复 `terminate_session()` 幂等。
   - 断点与懒加载：路径规范化、`verified` 回写、`pause_seq` 变更后旧变量响应丢弃。
   - 清单解析：合法/缺失字段/非法 `transport` / 未知 `schema_version` 校验。
2. **Mock DAP 回环集成测试**：在测试进程内启动基于 `stdio` 或本地回环 `TCP` 的轻量 mock DAP 服务端，完整跑通 `initialize → attach → setBreakpoints → configurationDone → stopped → stackTrace → scopes → variables → stepOver → disconnect`。
3. **壳层门禁验证（`flint-app`）**：合入前后执行 `scripts/bench_gpui.sh`（macOS / `--linux`），确认包体 `≤ 11 MiB`、热启动 `≤ 220 ms`、10 Tab 内存 `≤ 50 MB` 未回归，并在 UI 层覆盖关窗/切会话触发取消的逻辑测试。

## 附录 A：非规范性外部适配器接入参考示例

> **说明**：本附录仅用于说明不同生态的外部调试工具如何通过第 7 节声明式清单接入 `FlintEdit`，**不构成** `flint-dap` 核心契约，也不要求仓库内内置任何相关代码或依赖。

| 生态 / 工具 | 典型传输方式 | 接入思路（纯外部配置） |
| :--- | :--- | :--- |
| Rust / C / C++（`codelldb`） | `tcp` 或 `stdio` | 在用户级清单声明 `codelldb --port ...`（或 `--stdio`），项目级配置选择 `attach`/`launch` 并透传程序路径等 `arguments` |
| Python（`debugpy`） | `tcp` 或 `stdio` | 启动外部 `python -m debugpy.adapter` 或连接目标进程监听端口，通过 `configurations.arguments` 透传映射与调试选项 |
| JVM / Java（`java-debug` 等兼容 DAP 的服务端） | `tcp` | 由外部服务桥接 DAP 与 JDWP，项目级配置仅指向对应 `host:port` 与必要的透传参数 |
| 移动设备或容器目标（如 `adb` 端口转发） | `tcp` + hook | 通过 `hooks.pre_attach` 执行端口转发命令，通过 `hooks.post_terminate` 移除转发规则，核心会话仍只见标准本地 `TCP` DAP 端点 |
