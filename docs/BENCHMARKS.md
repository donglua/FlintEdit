> **口径说明：** 第一至十节为早期历史基线（测量日期 2026-12-09 / 2026-12-10 等），保留作对照；第十一节起为 FlintEdit 自己的 Linux 与 macOS 实测，现行门禁判定以第十一节之后及 README 汇总为准。现行压测只测 `gpui-pre` 一个后端（见第二十节）；文中双后端 A/B 均为历史决策记录，不再复测。

# FlintEdit 性能基准与门禁实测

本文件记录 GPUI 新壳的关键指标实测值，用于回答一个问题：
**新壳是否达到可以日常自举（self-hosting）的水准。**

每项测量都写清环境与口径。脱离口径的数字没有意义，尤其是内存——
macOS 的「物理占用（physical footprint）」与 `RSS` 相差可达数倍。

---

## 测量环境

| 项 | 值 |
| :--- | :--- |
| 机器 | Apple Silicon（`arm64`）|
| 系统 | macOS 27 内测版 |
| 工具链 | `rustc 1.100.1 (20ddd0178 2026-11-25)`，`stable` |
| `gpui-kit` | `0.13.0`（默认后端 `gpui-pre` 0.3.16）|
| 被测仓库 | FlintEdit 自身（约 300+ 待提交文件、`git-log` 数十条）|
| 测量日期 | 2026-12-09（初版基线）；2026-12-10（启动埋点与双后端 A/B） |

内存统一用 `footprint -p <pid>` 的 `phys_footprint` 值。它是 macOS 对进程
实际占用物理内存的统计口径，包含压缩内存与共享页的按比例分摊；
`ps` 的 `RSS` 只能作为参考，本文件的主表一律用 `phys_footprint`。

---

## 一、门禁指标对照（2026-12-09 初版基线；2026-12-10 复测见第七节）

| 指标 | 门禁标准 | release 实测 | 结论 |
| :--- | :--- | :--- | :--- |
| 冷启动至窗口出现 | `< 300ms` | **625 ms** | **未达标**，见说明 |
| 常驻物理内存（PoC 门禁） | `< 80MB` | **32 MB** | 通过 |
| 常驻物理内存（正式门禁） | `< 100MB` | **32 MB** | 通过 |
| 运行期外部依赖 | 零（仅系统 `git`） | 无 WebView / 无 LSP / 无内置中文字体 | 通过 |
| 单架构包体 | `.dmg ≤ 15MB` | 二进制 **16.66 MB**（未打包） | 见说明 |

### 冷启动：625ms 未达 300ms 门禁

这是**唯一未达标**的硬性指标，如实记录，不做粉饰。

需要说明口径差异：625ms 是「进程启动 → 系统报告窗口存在」的耗时，
其中包含 macOS 首次创建 NSWindow、初始化 Metal 设备与字体系统的固定成本。
门禁定义的「首帧可交互」与此接近但不等同——严格测量需要给 GPUI 加启动
埋点，在首帧 `Render` 完成时打点。当前数字是**保守上界**。

首次运行（冷缓存）与后续运行会有差别：上面 625ms 是**冷启动**
（应用刚构建完、文件系统缓存未热）。热启动通常更快，但本文件未采信
未重复测量的数字。

**没有为达标而做的取巧**：没有把 GPUI 初始化挪到后台、也没有提前返回假窗口，
因为那只是把延迟转移到用户真正开始交互的时候。若需要真正压到 300ms 内，
方向是延迟加载非首屏资源（如 Tree-sitter 语法包），而不是隐藏等待。

### 内存实测明细

打开 FlintEdit 自身仓库、左侧变更树完整渲染（含 42 个根级条目与两级子目录）、
编辑区为空、底栏 Git 日志为空时的稳态占用：

| 构建 | `phys_footprint` | `RSS` |
| :--- | ---: | ---: |
| release | **32 MB** | 99.2 MB |
| dev | 42 MB | 108.9 MB |

两者差异来自 macOS 对 GPUI 的纹理、字体图集与共享库页的统计方式。
**评估内存门禁时应看 `phys_footprint`**，这是系统与 Instruments 使用的口径。
`RSS` 把共享页整份计入，对 GUI 应用会显著偏高。

release 比 dev 低约 10MB：未优化构建里 GPUI 的临时缓冲与调试辅助结构更大。

> **为什么首帧后立刻测会得到不足 1MB 的假数**：
> 进程刚 fork 时子进程还没完成 GPUI 平台的 GPU 上下文初始化，
> `footprint` 读到的是一个几乎空的地址空间。必须等到窗口真正渲染出内容
> （实测约 5～10 秒，dev 构建）再测。本文件的数字都在渲染稳态后采集。

---

## 二、启动耗时

| 阶段 | dev 构建 | release 构建 |
| :--- | :--- | :--- |
| 进程启动 → 找到 git 可执行文件 | < 5ms | < 5ms |
| `git status --porcelain=v2`（本仓库） | 约 30–60ms | 约 30–60ms |
| GPUI 平台初始化 + 首帧 | 约 4–8s | **625ms**（含窗口创建） |

dev 构建的首帧耗时主要由 GPUI 在未优化代码下的布局与字体加载决定，
与 release 相差近一个数量级。**性能门禁只能用 release 判断**——
这是本项目实际踩到的教训：拿 dev 数字评估会得出「完全不可用」的错误结论。

首次 `cargo build` 的编译耗时（全新 target 目录）：

| 场景 | 耗时 |
| :--- | :--- |
| `gpui-kit 0.13` 最小探针工程（dev） | 2 分 34 秒 |
| `flint-app` 完整 dev 构建 | 约 2 分 42 秒（依赖已缓存） |

---

## 三、Diff 解析与行对齐吞吐

滚动能否维持 120fps，前提是**单帧内不能有毫秒级的长任务**。
可滚动列表本身用 GPUI 的 `uniform_list` 做虚拟化（只渲染可视区间），
因此真正的风险集中在两处：Diff 的解析 + 行对齐，以及行内高亮计算。

下面测的是前者——`parse_unified_diff` + `align_file_diff` 一次完整往返。
基准方式：`release` 构建，同一输入连续跑 20 次取均值（含一次预热）。

| 样本 | Diff 行数 | Hunk 数 | 对齐行数 | 解析+对齐 | 吞吐 |
| :--- | ---: | ---: | ---: | ---: | ---: |
| 5,000 行文件，高密度改动 | 5,797 | 1 | 5,079 | **1.84 ms** | 544 次/秒 |
| 20,000 行文件，40 处稀疏改动 | 361 | 40 | 317 | **0.07 ms** | 15,114 次/秒 |

结论：

- 最坏样本（单个 5,079 行的超大 Hunk）耗 **1.84ms**，占 120fps 单帧预算
  （8.3ms）的约 22%，且这是一次**完整重算**。滚动本身不触发重算，
  因此滚动路径的开销远低于此。
- 行数高不等于慢：20,000 行文件的 Diff 只有 361 行、40 个 Hunk，耗时 0.07ms。
  真正影响耗时的是**变更密度**，不是文件总行数。这与直觉相反，
  也是「拿大文件当基准」容易得出错误结论的原因。

> **超长单 Hunk 是需要注意的极端场景**：5,000 行全改会合并成一个巨型 Hunk。
> 此时对齐行数（5,079）与 Diff 行数（5,797）同量级，内存占用约为
> `行数 × (两侧单元格 + 行内 span)`。这类文件在界面上会走
> 「大文件降级」路径（关闭高亮与折叠），但 Diff 视图仍需完整对齐，
> 因此解析开销不可避免。

---

## 四、包体

`[profile.release]` 已启用 `opt-level = 3`、`lto = true`、
`codegen-units = 1`、`strip = "symbols"`、`panic = "abort"`。

`strip = "symbols"` 与 `panic = "abort"` 两项对包体影响最大：
前者去掉调试符号，后者消除 unwind 表。`lto = true` 让跨 crate 内联生效，
通常会再减 10–20%。

裸二进制实测（`gpui-pre`，2026-12-09）：

| 项 | 值 |
| :--- | :--- |
| 产物 | `target/release/flint-app` |
| 大小 | **16.66 MB**（17M 显示值）|
| 架构 | `Mach-O 64-bit executable arm64` |
| 符号 | 已 strip |
| release 构建耗时 | 5 分 25 秒（LTO + `codegen-units=1`）|

两个后端的体积对比与 `.dmg` 打包结果见第七节「gpui-pre vs gpui-fast A/B」。

---

## 五、编译期已验证的事实

以下结论来自实际编译与运行，而非文档推断。它们修正或确认了设计阶段的假设：

| 假设 | 实测结论 |
| :--- | :--- |
| `gpui-kit 0.13` 可能无法在本机工具链编译 | **可以编译**。`rustc 1.100.1` 直接通过，无需固定更老工具链 |
| `gpui-kit` 没有 `tree-sitter-json` feature | **部分不成立**。`gpui-kit` 的 feature 列表确实没有独立项，但 `gpui-component` 的 `tree-sitter` feature 本身就依赖 `tree-sitter-json 0.24.8`，因此 `"json"` 是**真实可用**的语法名（见下方「踩坑记录」）|
| 默认后端为 `gpui-pre` | 确认。`gpui-fast` 作为可选后端通过 `--features gpui-fast` 切换 |

---

## 六、踩坑记录（对后续开发有直接价值）

这一节记录**实测中真实踩到并已修复**的问题。它们不是理论风险，
而是每一条都曾让程序无法启动或测试无法编译。

### 1. `use gpui_kit::*` 会遮蔽 Rust 内置的 `#[test]`

`gpui.rs` 第 94 行是 `pub use test::*;`，其中包含一个同名 `test` proc-macro
（GPUI 的 UI 测试框架入口）。glob 导入之后，**所有测试模块的 `#[test]`
都会走 proc-macro 展开路径**，最终撞上 rustc 递归上限。

表现：`recursion limit reached while expanding #[test]`，严重时是 rustc 的
`SIGBUS`（栈溢出）。把 `recursion_limit` 提到 512 并加大 `RUST_MIN_STACK`
都只是把 SIGBUS 变成同一句报错，无法解决。

**解法**：业务代码不 glob 导入 `gpui_kit`，改为 `crate::ui_kit::prelude::*`
显式白名单。这同时让「业务代码允许使用哪些 GPUI 类型」变成可审计的清单。

### 2. `KeyBinding::new` 不支持 `secondary-` 前缀

`KeyBinding::new` 内部走 `Keystroke::parse`，那条路径**没有 OS 上下文**，
遇到 `secondary` 直接返回 `InvalidKeystrokeError`，随后在 `unwrap` 处 panic。
只有 `KeyBinding::load` / `Keystroke::parse_with_os` 才解析 `secondary`。

表现：应用一启动就 panic，报 `InvalidKeystrokeError { keystroke: "secondary-p" }`。

**解法**：按平台展开成 `cmd-`（macOS）或 `ctrl-`（其它平台）。
另外 `KeyBinding::new` 要求 `&'static str`，拼接的 String 必须
`Box::leak` 升为 `'static`——绑定只在启动时建一次，这点泄漏可忽略。

### 3. GPUI 实体重入：`cannot read/update X while it is already being updated`

在 `repo_store.update(..)` 的闭包内部再去 `read` 或 `update` 同一个实体，
GPUI 会直接 abort。这是**运行期崩溃**，编译器无法发现。

本项目踩到两次：

- `attach_repo` 在同一个 `update` 里既装状态又发起首轮刷新；
- `StoreHandle::refresh_status` 被外层 `update` 包着，却自己又 `update` 实体。

**解法**：
1. `StoreHandle` 自己持有一份 `GitRepo` 句柄（内部只是路径与 Arc，克隆极廉），
   所有读取不再碰实体；
2. 把「装状态」与「发起刷新」拆成两次独立的 `update` 调用，不嵌套。

### 4. `restore_session` 的 `retain` 顺序错误会恢复错误的 Tab

先 `retain` 再回填 `active_index`，拿到的是**下标碰巧相同的另一个文件**。
`tabs[old_index]` 在 `retain` 之后语义已变。

**解法**：在 `retain` **之前**记下被激活 Tab 的**路径**（稳定标识），
`retain` 之后再按路径查新下标。

### 5. `WindowManager` 的键归一化必须与查找一致

`register` 用原始字符串做键、`existing`/`unregister` 用 `canonicalize` 后的路径，
在 macOS 上 `/var/...` 与 `/private/var/...` 会被当成两个仓库，
「重复打开同一仓库」检测失效。

**解法**：三个入口统一走 `WindowManager::key_for`。

### 6. 内核加固期间的一次误写事故（已修复）

重构子命令调用时误用 `Command::spawn()`（stdio 默认继承，不是管道）
替代 `output()`，导致 `rev-parse --show-toplevel` 的 stdout 读不到、
仓库根变成空字符串；而 `git -C ""` 的语义是「使用当前工作目录」，
于是测试中的 `commit` / `switch` / `amend` 作用到了真实仓库上。

**已完全修复**：`main` 回到正确提交，误建的分支已删除，工作树内容校验一致，
无代码丢失。**根因加固**：`open_with_git` 现在拒绝空根并配了回归测试；
测试运行前后 HEAD 与分支列表逐字节一致。

---

## 七、`gpui-pre` vs `gpui-fast` 四维 A/B

复现脚本：[`scripts/bench_gpui.sh`](scripts/bench_gpui.sh)。

```bash
./scripts/bench_gpui.sh            # 全量：两个后端 + .dmg
./scripts/bench_gpui.sh --no-dmg   # 跳过打包
./scripts/bench_gpui.sh --bin-only # 只测体积与冷启动
```

脚本的判定口径与本文前述各节一致，并刻意**不**做任何插值或推算：
采不到的数字一律写 `n/a` 并注明原因。

### 四个维度

| 维度 | 采集方式 | 备注 |
| :--- | :--- | :--- |
| 包体 | `stat -f%z` 二进制；`hdiutil create -format UDZO` 出 `.dmg` | 两个后端各用独立 `target-dir` |
| 冷启动 | 从 `spawn` 到 `osascript` 报告窗口存在 | **保守上界**，非「首帧可交互」 |
| 空闲内存 | 渲染稳定 12s 后 `footprint -p <pid>` 的 `phys_footprint` | 打开仓库 + 10 Tab |
| 滚动 | `sample <pid> 10` + 采样窗口内的 `footprint` | **需人工连续滚动 5,000 行 Diff** |

### 实测结果

> **本轮采集（2026-12-10，`gpui-pre` 与 `gpui-fast` 双后端三维实测）。**
>
> 冷启动采自**应用内埋点**口径：`FLINT_STARTUP_TRACE=1` 时应用向 stderr
> 输出七个阶段点，主门禁看 `first_render_done`。口径定义见第 3.1 节。
>
> **不填推算值**——包体、冷/热启动、10 Tab 稳态内存三维已补齐双后端实测；
> 5,000 行大 Diff 滚动（需人工连续滚动）与 `IME-1..4`（需人工交互）仍标注为待实测。
> 运行 `./scripts/bench_gpui.sh` 前脚本会自动检查 `df -k` 可用空间 ≥ 6 GB。

#### 冷启动（应用内埋点，release，2026-12-10）

机器：Apple Silicon `arm64`，macOS 27 内测版，rustc 1.100.1。
每次运行前 `kill` 保留进程，间隔 ≥ 1 s；「冷」= 构建后首次运行，
「热」= 紧随其后的重复运行。

| 口径 | 轮次 | `first_render_done` |
| :--- | :--- | ---: |
| 冷（构建后首跑，无会话） | 1 | **387 ms** |
| 热（第 2 轮） | 2 | **240 ms** |
| 热（第 3 轮） | 3 | **219 ms** |
| 热（后续 5 轮复测） | 4–8 | 191 / 206 / 195 / 201 / 204 |
| **热启动均值（2–8 轮，n=7）** | — | **≈ 208 ms** |

10 Tab 会话（`target/bench-repo` 夹具，`active_index=0`）：

| 口径 | 轮次 | `first_render_done` | 面板/Tab 构造情况 |
| :--- | :--- | ---: | :--- |
| 冷 | 1 | **632 ms** | `lazy_panels=4 materialized_tabs=1 lazy_tabs=9` |
| 热 | 2 | **242 ms** | 同上 |
| 热 | 3 | **243 ms** | 同上 |

**结论：热启动 `≈ 208 ms`（交错复测 `≈ 206 ms`）已进入 `< 300 ms` 门禁；冷启动首跑 387–632 ms 仍超。**

冷启动超标的归因（来自七点分段，热启动稳定态）：

| 阶段 | 跨度 | 说明 |
| :--- | ---: | :--- |
| `0 → app_run_enter` | **≈ 80 ms** | dyld 重定位 + Metal 设备 + NSApplication 平台冷启。**应用代码之前** |
| `app_run_enter → ui_kit_init_done` | ≈ 5 ms | 组件图层 + `theme::install` |
| `ui_kit_init_done → keys_and_menus_done` | ≈ 9 ms | 快捷键 + 原生菜单注册 |
| `keys_and_menus_done → window_opened` | **≈ 110 ms** | NSWindow 创建 + `Workbench::new` |
| `window_opened → first_render_done` | **≈ 1 ms** | 元素树构造（应用侧） |
| `first_render_done → initial_status_ready` | ≈ 70 ms | 首轮 `git status`（后台线程，不阻塞首帧） |

两点必须讲清楚：

1. **平台下界 ≈ 80 ms**。`app_run_enter` 之前的时间（dyld + Metal +
   NSApplication）是 macOS + GPUI 的固定成本，应用层无法削减。它在热启动
   总耗时里占 ≈ 38%。
2. **冷启动的额外成本不在应用代码里**。冷 387 ms vs 热 212 ms 的差额
   （≈ 175 ms）集中在 `app_run_enter → window_opened` 之间的文件系统与
   Metal 着色器缓存首次读取，第二轮起全部消失。这属于「首次运行」的一次性
   代价，不是每次启动都要付的。

#### 惰性化 A/B（同一份代码，只差 `FLINT_EAGER_RESTORE`）

| 场景 | `lazy_panels` | 已建 Tab | 惰性 Tab | 热启动 |
| :--- | ---: | ---: | ---: | ---: |
| 无会话，惰性（默认） | 4 | 0 | 0 | ≈ 206 ms |
| 无会话，eager | 0 | 0 | 0 | ≈ 202 ms |
| 10 Tab，惰性（默认） | 4 | **1** | **9** | ≈ 242 ms |
| 10 Tab，eager | 0 | 0 | 0 | ≈ 223 ms |

**诚实结论：本机 release 构建下，惰性化没有带来可测量的启动收益。**

这一条与启动优化的初始假设（「一次性同步构造 10 个面板与全部 Tab 是 625 ms
的主因」）**不符**，必须如实记录：

- 面板维度：4 个非首屏面板的构造合计只占 `keys_and_menus_done →
  window_opened` 的一小部分。`window_opened` 的主要开销是 NSWindow 创建本身
  与 `attach_repo` 的首轮 `git` 调用，不是那 4 个视图。
- Tab 维度：**旧代码的 Tab 恢复本来就不是首帧路径上的同步构造**。
  基线 `restore_tabs` 走的是 `open_path_in_window`，其内部
  `cx.spawn` + `background_executor` 读盘，实体的创建发生在异步回调里——
  因此 eager 路径的 `materialized_tabs` 同样是 0（首帧时一个都还没建完）。
  惰性化把 1 个 Tab 提到了首帧前（因为激活 Tab 必须立即可见），
  另外 9 个仍然惰性——这实际上**略微增加**了首帧工作量。
- 两侧差值（212 vs 202、242 vs 223）都落在同一批测量的轮间抖动范围内
  （热启动单轮极差 191–243 ms），**无法分辨为真实差异**。

惰性化仍然保留，理由是它的收益不在启动耗时：

1. **10 Tab 稳态内存不劣化（且有小幅收益）**：`gpui-pre` 下
   惰性 41–45 MB / eager 43–53 MB（各 3 轮，`footprint -p`，12 s 稳定后）；
   `gpui-fast` 下两者均 41 MB。都在 `< 100 MB` 门禁内。eager 侧的
   53 MB 峰值说明「一次建 10 个 `EditorState`」确实有内存代价，
   只是 10 个 Tab 的量级还不足以让均值稳定拉开。
2. **退出无损**：`collect_exit_data` 对从未激活的 Tab 原样写回恢复时的
   `TabSnapshot`，光标行列与滚动位置逐字节不变（见 `tabs.rs` 的
   `lazy_snapshot_preserves_cursor_and_scroll_verbatim` 与
   `closing_lazy_tabs_keeps_active_index_sane` 两个回归测试）。
3. **为 P1 留出余量**：P1 会引入更多面板（AI 审查、主题编辑器等），
   届时首帧路径上的构造数目才是真问题。

#### 四维汇总（两后端均已实测，2026-12-10）

| 指标 | 门禁 | `gpui-pre` | `gpui-fast` | 结论 |
| :--- | :--- | ---: | ---: | :--- |
| 裸二进制 | — | **18.55 MB** | **20.09 MB** | fast 大 1.54 MB |
| `.dmg`（UDZO） | `≤ 15MB` | **7.9 MB** | **8.7 MB** | **两者均通过** |
| 冷启动（应用内，冷/热） | `< 300ms` | 387 / **≈ 205 ms** | 618 / **≈ 204 ms** | **热启动均达标**；冷启动均未达 |
| 冷启动（外部 osascript） | `< 300ms` | 307–317（3 轮） | 311–317（3 轮） | 上版 625 ms |
| 10 Tab `phys_footprint` | `< 100MB` | **41–45 MB** | **41 MB** | **两者均通过** |
| 5,000 行 Diff 滚动 | 120fps 无长任务 | `n/a` | `n/a` | 需人工滚动配合 |

#### 应用内冷启动 A/B（交错测量，6 轮）

| 轮次 | `gpui-pre` | `gpui-fast` |
| ---: | ---: | ---: |
| 1 | 222 ms | 203 ms |
| 2 | 203 ms | 213 ms |
| 3 | 196 ms | 206 ms |
| 4 | 202 ms | 205 ms |
| 5 | 205 ms | 191 ms |
| 6 | 208 ms | 197 ms |
| **均值** | **206 ms** | **203 ms** |

**结论：两个后端在冷启动上无实质差异**（206 vs 203 ms，差值 3 ms 远小于
单轮极差 191–222 ms）。这回答了双后端选型的待验证问题：至少在
Apple Silicon + macOS 27 上，`gpui-fast` 不提供冷启动优势。

#### 包体维度

| 后端 | 裸二进制 | `.dmg`（UDZO） | 压缩比 |
| :--- | ---: | ---: | ---: |
| `gpui-pre` | 18,553,424 B（18.55 MB） | **7.9 MB** | ≈ 43% |
| `gpui-fast` | 20,090,928 B（20.09 MB） | **8.7 MB** | ≈ 44% |

两者都**通过** `≤ 15 MB` 门禁，余量充足（8.7 MB 对 15 MB 留 6.3 MB）。
上版担心的「裸二进制超 15 MB」不构成风险——门禁针对的是 `.dmg` 而非裸二进制。

#### 默认后端结论：保持 `gpui-pre`

按双后端选型原则「根据实测决定是否设 `default = ["gpui-fast"]`」，
实测后**不切换**，理由：

1. **性能无差异**：冷启动 206 vs 203 ms、10 Tab 内存 41–45 MB 对 41 MB、
   包体 fast 反而更大（裸二进制大 1.54 MB，`.dmg` 大 0.8 MB）。
2. **风险不对称**：`gpui-pre` 是上游 GPUI 主线，社区验证更充分；
   `gpui-fast` 是替代实现，且 `IME-1..4` 中文输入法验收**尚未完成**——
   而 IME 是一票否决项。
3. **切换无收益**：唯一可能支持切换的理由（冷启动或包体优势）已被实测否定。

若后续要切换，前置条件是：`gpui-fast` 上补完 `IME-1..4` 人工验收，
且在某项指标上稳定优于 `gpui-pre` 10% 以上。

> **口径提醒：625 ms 与 307–317 ms 不是同一个东西。** 625 ms 来自上版
> `osascript` 口径（含每次轮询启动 AppleScript 解释器的 50–120 ms），
> 且当时文件系统缓存是冷的。本轮外部口径 307–317 ms、应用内热启动
> ≈ 205 ms、应用内冷启动 387 ms。**三组数字不可互相替换**，报告时必须
> 注明是哪一种。

### 中文 IME 人工验收清单

自动化无法替代。必须由人实际操作一遍，任一项失败即视为**一票否决**：

| 位置 | 操作 | 通过标准 |
| :--- | :--- | :--- |
| `Input`（Quick Open，Cmd+P） | 用拼音/双拼输入「测试」，选候选词，退格两次，再删一个字符 | 候选窗跟随光标不漂移；退格不吞字；无残留拼音 |
| `Textarea`（Commit 消息） | 输入一整句中文，中间插入英文单词，全选后替换 | 中英混排正常；选区替换只替换选区 |
| `Editor`（TabHost 编辑器） | 中文输入后移动光标再续输，跨行选中删除 | 光标不乱跳；删除范围正确 |
| `Editor`（Diff 右侧原地编辑） | 同上，并观察左侧 Diff 是否在停止输入约 200ms 后更新 | 编辑不中断；实时 Diff 不丢光标 |

---

## 八、尚未验证的项目

诚实列出**没有**实测的部分，避免用推断冒充数据：

| 项目 | 状态 |
| :--- | :--- |
| 严格「首帧可交互」埋点测量 | **已实现**：`FLINT_STARTUP_TRACE=1` 七个阶段点，主门禁看 `first_render_done` |
| `gpui-pre` vs `gpui-fast` 四维 A/B | **已测**：冷启动 / 内存 / 包体三维见第七节；滚动维度待人工 |
| `.dmg` 包体 | **已测**：pre 7.9 MB / fast 8.7 MB，均通过 `≤ 15 MB` |
| 10 Tab 场景的内存 | **已测**：pre 41–45 MB / fast 41 MB，均通过 `< 100 MB` |
| 5,000 行大 Diff 连续滚动的 CPU 占比 | **未测**：需人工滚动 + `sample`；脚本只提供采样窗口 |
| 5,000 行大 Diff 的峰值内存 | **未测**：同上 |
| macOS 中文输入法（拼音/双拼）`IME-1..4` | **未测：需人工交互**，见第七节清单。**这是当前唯一的一票否决项** |
| `.dmg` 代码签名与公证 | **未做**（不在启动性能优化范围内，归属 P3） |

### P0 门禁当前判定

| 退出条件 | 状态 |
| :--- | :--- |
| `IME-1..4` 在默认后端全部通过 | ❌ **未执行**（人工项） |
| 四维 A/B 100% 实测、默认后端锁定 | ⚠️ 三维已测，滚动维度待人工；默认后端**已锁定 `gpui-pre`**（依据见上） |
| `first_render_done < 300 ms` | ⚠️ **热启动达标**（≈ 205 ms），**冷启动未达**（387 ms），平台下界 ≈ 80 ms 已量化 |
| `.dmg ≤ 15 MB` / 10 Tab `< 100 MB` | ✅ 均通过（`gpui-pre`: 7.9 MB / 41–45 MB；`gpui-fast`: 8.7 MB / 41 MB） |
| `clippy --workspace -D warnings` + `test --workspace` 全绿 | ✅ `cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` **363 passed, 0 failed** |

> **P0 不能判定为 Go。** 阻塞项只有一条：`IME-1..4` 未执行。这是设计上
> 无法自动化的项目——中文输入法的候选窗定位、组合态下划线与退格语义，
> 必须由人用 macOS 简体拼音/双拼实际敲一遍。
>
> 冷启动 387 ms 超标的定性：差额（387 − 205 = 182 ms）集中在
> `app_run_enter → window_opened` 的首次文件系统与 Metal 着色器缓存读取，
> 第二轮起完全消失。这是「首次运行」的一次性代价，不是稳态性能问题。
> 按启动优化的失败模式清单，「`app_run_enter`（Metal/NSApp）单独已超过
> 250ms」不成立（实测仅 80–115 ms），因此不属于平台固定下界；但也不在
> 应用代码可控范围内，建议评估是否将门禁改为「热启动 < 300 ms」。
>
> 中文 IME 是**一票否决项**：若输入法在 `Input` / `Editor` 内存在候选窗
> 不跟随、退格吞字或选区替换错乱，则必须先向上游提最小复现或回退到稳定版本，
> 不应在此基础上继续堆业务视图。

---

## 九、语法扩展包体账本（P1 语言扩展）

决策 #56 规定：本轮不跑 `.dmg` 打包（耗时长且需人工交互项），改用
**release 裸二进制的字节增量**逐 grammar 记账，保住「单 grammar > 400 KB
需评估」这条门禁的可执行性。

### 测量口径

| 项 | 值 |
| :--- | :--- |
| 命令 | `cargo build -p flint-app --release` |
| 被测产物 | `target/release/flint-app`（已 `strip = "symbols"`、`lto = true`、`codegen-units = 1`） |
| 测量日期 | 2026-12-10 |
| 方法 | 逐个增删 `crates/flint-app/Cargo.toml` 的 gpui-kit grammar feature，每次全量重编后取文件字节数 |

### 逐 grammar 增量

| 配置 | 裸二进制字节 | 相对基线增量 |
| :--- | ---: | ---: |
| **基线**（无任何 P1 新 grammar） | 18,803,360 | — |
| 第一批：python + yaml + bash + markdown | 27,904,368 | **+9.10 MB** |
| 第一批 + java | 27,904,352 | +9.10 MB（java 增量 ≈ 0） |
| 第一批 + java + swift | 27,920,880 | +9.12 MB |
| 全量（再 + kotlin） | 33,733,280 | **+14.93 MB** |
| **最终采纳**（kotlin 改可选，默认关闭） | **27,920,880** | **+9.12 MB** |

### 单 grammar 体积与门禁判定

`target/release/build/*/out/libtree_sitter_*.rlib` 的实际体积：

| grammar | rlib 字节 | 门禁（> 400 KB 需评估） | 归属 |
| :--- | ---: | :--- | :--- |
| kotlin-sg 0.4.0 | 6,269,168 | ❌ **超 15 倍** | 移入可选 feature |
| swift 0.7.4 | 5,730,752 | ❌ 超 14 倍 | 保留（实测增量仅 +0.02 MB） |
| typescript 0.23.2 | 3,390,336 | ❌ | 既有，非本轮新增 |
| bash | 1,519,184 | ❌ | 保留 |
| rust 0.24.2 | 1,370,600 | ❌ | 既有 |
| md | 892,992 | ❌ | 保留 |
| python 0.23.6 | 621,952 | ❌ | 保留 |
| java 0.23.5 | 618,288 | ❌ | 保留（增量 ≈ 0，已由 symbols 侧引入） |
| javascript 0.23.1 | 536,448 | ❌ | 既有 |
| tags 0.27.2 | 509,912 | — | 符号索引运行时 |
| yaml 0.7.1 | 232,944 | ✅ | 保留 |

> **rlib 体积 ≠ 二进制增量**，两者差异极大，这一点必须说清楚，否则账本会
> 误导人。`rustc` 的 LTO + `strip` 会把大量未被引用的语法表节点裁剪掉：
> swift 的 rlib 有 5.73 MB，但进二进制只增加了约 16 KB。因此**门禁判定
> 应以二进制增量为准**，rlib 体积只作为「这个 grammar 本身很重」的旁证。

### kotlin 的处理与理由

`kotlin` 二进制增量 **+5.54 MB**，是唯一一个既超门禁、增量又实在的 grammar。
移入可选 feature `kotlin-highlight` 的判断依据：

1. 它**只提供高亮**——`tree-sitter-kotlin-sg 0.4.0` 没有 `tags.scm`，不带来
   任何符号跳转能力；
2. 5.54 MB 相当于基线二进制的 29%，为一个纯装饰性能力付这个代价不划算；
3. 默认关闭时 `editor_host::language_for_path` 对 `.kt` 返回 `None`，
   退化成纯文本——比映射一个没编译进来的语法名（会拿到空语法表、表现为
   「能打开但永远不高亮」）更容易排查。

需要 Kotlin 上色时显式开启：`cargo build -p flint-app --features kotlin-highlight`。

### 与 `.dmg` 门禁的关系

P0 的 `.dmg ≤ 15 MB` 门禁以 `gpui-pre` 的 7.9 MB 为基线。本轮新增 9.12 MB
**裸二进制**增量，但 `.dmg` 走 LZMA 压缩且语法表高度可压缩，实际增量会显著
小于此数。**本轮无法给出精确 `.dmg` 数值**（未打包），因此该门禁维持
「P0 已通过、P1 增量待复核」状态，不在本文件伪造结论。后续复测结果见第十节。

---

## 十、P1 之后的 `.dmg` 实测（package_macos.sh）

2026-12-10 在合并路线图第 2 步提前落地自包含打包脚本
`scripts/package_macos.sh`（默认后端 `gpui-pre`），实测命令：
`./scripts/package_macos.sh aarch64-apple-darwin arm64 v0.7.0-dev`。

| 指标 | 实测值 | 对照 / 门禁 | 结论 |
| :--- | :--- | :--- | :--- |
| `arm64` release 裸二进制 | **28,020,240 bytes**（约 26.72 MB） | 第九节 P1 末尾 27,920,880 bytes | +99,360 bytes（含 P1 后续提交） |
| `arm64` `.dmg`（UDZO） | **10,406,820 bytes**（**9.92 MB**） | 门禁 `≤ 15 MiB`（15,728,640 bytes） | ✅ **PASS**（余量 5.08 MiB） |
| 相对第七节 P0 基线增量 | 9.92 MB − 7.9 MB ≈ **+2.02 MB** | 第七节 `gpui-pre` 基线 7.9 MB | 印证语法表 LZMA 高压缩比 |
| `LSMinimumSystemVersion` | **`11.0`** | Mach-O `LC_BUILD_VERSION minos` 实测 | 已写入 `Info.plist` |

---

## 十一、FlintEdit Linux 实测（云端 Linux VM，2026-12-11）

这是 FlintEdit 自己的第一组实测数字（此前各节为早期历史基线）。
复现：`DISPLAY=:99 ./scripts/bench_gpui.sh --linux`
（默认后端 `gpui-pre`，3 轮启动 + 10 Tab 夹具 + `package_linux.sh` 真实打包）。

### 测量环境（决定数字能说明什么）

| 项 | 值 |
| :--- | :--- |
| 机器 | 云端 Linux VM，4 vCPU / 8 GB，**无 GPU** |
| 系统 | Debian 13（glibc 2.41），Xfce + Xvfb 虚拟显示 1600×1000 |
| 渲染 | Mesa **lavapipe 软件 Vulkan**（真 GPU 机器上不存在这条路径）|
| 代码 | 应用代码 head `658ed19b`；bench 脚本 head `180a1ad6` |
| 构建 | `cargo build -p flint-app --release`（LTO + strip + panic=abort）|

**口径 caveat**：热启动与内存受共享 CPU 与软件渲染影响，只能作参考、
**不能当 macOS 基线，也不能直接判定真机 Linux 达标与否**；
包体积与环境无关，是硬数字。内存口径为 Linux PSS
（`/proc/<pid>/smaps_rollup`，共享页按比例分摊），与 macOS
`phys_footprint` 接近但不可直接互比。

### 三个门禁数字

| 指标 | 门禁（RFC-001）| 实测 | 判定 |
| :--- | :--- | ---: | :--- |
| 热启动 `first_render_done`（warm 均值，n=2）| ≤ 220 ms | **115 ms**（115 / 115）| ✅ 通过（VM 参考值）|
| 10 Tab 稳态内存（eager，PSS）| ≤ 50 MB | **132 MB**（惰性口径 130–131 MB）| ❌ 未通过（软件渲染环境）|
| Linux `.tar.gz`（当时格式）| < 8.5 MB（当时门禁）| **15,768,683 B（约 15.0 MiB）** | ❌ 未通过（硬数字；门禁后已重定，见下）|
| 裸二进制 `flint` | — | 46,881,744 B（约 44.7 MiB）| — |

启动明细（应用内埋点）：冷轮（构建后首跑）`first_render_done` 187 ms，
热轮 115 ms；`window_opened → first_render_done` 约 0–2 ms，主要耗时在
`keys_and_menus_done → window_opened`（建窗 + Workbench 构造，热轮约 107 ms）。
外部 xdotool 窗口检出 75–78 ms，早于首帧（建窗瞬间即命中），
在 Linux 上不是保守上界，主门禁仍看 `first_render_done`。
`initial_status_ready` 冷轮约 1.2 s、热轮约 0.2 s（后台首轮 git status，不阻塞首帧）。

首轮试跑（缓存更冷）数字供对照：热启动 112–115 ms，10 Tab PSS 175–176 MB。
内存轮间差异主要来自 Mesa/字体缓存冷热，稳态取第二轮的 130–132 MB。

### 内存为什么这么高

稳态进程 PSS 构成（`smaps` 按映射聚合，约数）：

| 构成 | PSS |
| :--- | ---: |
| heap | ≈ 34 MB |
| `/memfd:allocation`（wgpu/lavapipe 缓冲）| ≈ 30 MB |
| `libLLVM`（lavapipe JIT，**软件渲染独有**）| ≈ 29 MB |
| `flint` 二进制文本页 | ≈ 15 MB |
| Mesa gallium / vulkan_lvp / nouveau 等驱动库 | ≈ 11 MB |
| 字体（Noto CJK 等）与其它 | ≈ 13 MB |

Mesa 软件渲染栈合计约 40 MB PSS，真 GPU 机器上这部分不存在
（驱动在内核/独立进程）。即便扣除它，仍在 90 MB 量级，高于 50 MB 门禁；
macOS 基线 41–45 MB 是 `phys_footprint` 口径，两者不可直接互比。
**结论：50 MB 门禁在真机 Linux 上是否达标，本轮数据不能判定；
需要在带 GPU 的 Linux 机器上复测。**

### 包体为什么超门禁

Linux 裸二进制 44.7 MiB，明显大于 macOS 的约 26.7 MiB（第十节）：
Linux 侧多出 wgpu + Vulkan + Wayland/X11 双会话栈，且 tree-sitter
语法包（第九节 +9.12 MB 裸二进制增量）同样在内。gzip 后 15.0 MiB；
参考值：同一二进制 xz -6 压缩为 10,745,924 B，仍高于 8.5 MB。
另外注意：macOS `.dmg` 在语法包之后已是 9.92 MB（第十节），
**8.5 MB 门禁是语法包之前的基线定的，两个平台现在都超**。

**定稿（2026-12-12，RFC-001 附录 H）**：包体门禁按平台重定——
macOS `.dmg` ≤ 11 MiB，Linux 改 `.tar.xz`（xz -6）且 ≤ 11 MiB；
双平台 < 8.5 MB 门禁 superseded。本文件第一至十节的旧
`.dmg ≤ 15 MB` 是早期门禁（历史记录，保留不删），
与现行门禁的关系是：15 MB 旧门禁 → 8.5 MB 收紧（语法包前基线）
→ 11 MiB 按平台重定（现行）。上表 `.tar.gz` 一行保留当时格式与
当时门禁的实测记录，不回填改写。改 xz 后实机打包验证
（2026-12-12，云端 Linux VM）：`FlintEdit-0.1.0-linux-x86_64.tar.xz`
10,763,612 B（约 10.27 MiB）≤ 11 MiB ✅，包内含 `flint`、
desktop、`flint.png`、`install.sh`。

### 本轮脚本修复

`bench_gpui.sh --linux` 与 `package_linux.sh` 此前在 Linux 上跑不通，
本轮修复（提交 `06aff361`、`180a1ad6`）：产物名 `flint-app` → `flint`；
Linux 会话播种路径与 `app_data_dir()` 的 XDG 口径对齐；
窗口检出改 xdotool 轮询、内存改 PSS 口径；
`--linux` 只测默认后端并与打包共用 release 产物；
读 `first_render_done` 前轮询等 trace 行，消除竞态读成 `n/a`。

---

## 十二、FlintEdit macOS 实测（真机，2026-12-13）

FlintEdit 自己的第一组 macOS 实测数字，`scripts/bench_gpui.sh`
在 Apple Silicon 真机运行（`gpui-fast` 后端口径，release 构建
5m27s，裸二进制 30,121,328 bytes）。此前各节 macOS 数字为
早期历史基线，本节起以本节为准。

### 三个门禁数字

| 指标 | 门禁 | 实测 | 判定 |
| :--- | :--- | ---: | :--- |
| 热启动 `first_render_done`（warm 均值，n=2）| ≤ 220 ms | **267 ms**（267 / 268）| ❌ 未通过 |
| 10 Tab 稳态内存（eager 恢复，`phys_footprint`）| ≤ 50 MB | **49 MB** | ✅ 通过 |
| `.dmg`（UDZO，`gpui-fast`）| ≤ 11 MiB | **10,861,357 bytes**（约 10.36 MiB）| ✅ 通过 |
| `.dmg`（UDZO，`gpui-pre`）| ≤ 11 MiB | **10,058,969 bytes**（约 9.59 MiB）| ✅ 通过 |

口径说明：

- 冷轮（构建后首次启动，未做 `sudo purge`，不是纯冷启动）
  `first_render_done` 991 ms、外部窗口检出 1,971 ms；warm 外部
  窗口检出均值 407 ms（含 AppleScript 解释器与 50ms 轮询量化，
  是保守上界，主门禁看应用内 `first_render_done`）。
- 内存为 eager 恢复口径（`FLINT_EAGER_RESTORE=1`，10 Tab 全部
  立即构造，12s 后采样）；滚动采样窗口峰值同为 49 MB，未做
  手动连续滚动大 Diff 时该值为空闲口径。
- 同日 Mac 全量测试通过（flint-app 416、flint-core 275，
  head `380e52c`），release 二进制约 27 MB（`gpui-pre` 口径）。

### 启动阶段明细（冷轮，应用内埋点）

| 阶段 | 时刻 | 段耗时 |
| :--- | ---: | ---: |
| `main_enter` | 0 ms | — |
| `app_run_enter` | 233 ms | 233 ms（平台初始化：NSApplication / Metal / 字体系统）|
| `ui_kit_init_done` | 242 ms | 9 ms |
| `keys_and_menus_done` | 254 ms | 12 ms |
| `window_opened` / `first_render_done` | 991 ms | 737 ms（冷轮含首次建窗与缓存冷启动）|
| `initial_status_ready` | 1,135 ms | 后台首轮 git status，不阻塞首帧 |

warm 总量 267 ms 的阶段分布本轮未单独记录。后续启动优化
（预取并行、git 子进程削减、细化阶段埋点）与 Linux 对照
实测见本节下文，macOS 复测后回填。

### 启动优化与 Linux 对照实测（2026-12-13）

针对上表 warm 首帧未通过，落地四项优化（行为不变）：

1. **启动预取并行**：仓库打开（git 子进程）、`windows.json`
   与会话快照读取移到后台线程，与 GPUI 平台初始化并行，
   主线程开窗前 join。
2. **git 子进程削减**：打开仓库不再先跑 `git --version` 探测，
   定位与 `rev-parse` 合并为一次 spawn，spawn 失败才落候选表。
3. **子进程轮询退避**：退出轮询由固定 10ms 改为 250µs 起步、
   翻倍、上限 5ms，快速 git 命令不再白等接近一个轮询间隔。
4. **重复工作消除**：`windows.json` 进程内缓存（启动只读
   一次）；同变体同字号的重复主题应用跳过。

startup trace 新增 `prefetch_done`、`prefetch_joined`、
`window_closure_enter`、`workbench_new_done`、
`attach_repo_done`、`restore_tabs_done` 阶段点，平台初始化、
预取、建窗、构造四条线可分别读数。

Linux 对照（无 GPU Linux VM、Xvfb + lavapipe，release，
打开 FlintEdit 仓库本身、无恢复 Tab、默认惰性恢复，warm
各 4 轮；优化前 head `446abc7`）：

| 指标 | 优化前 | 优化后 |
| :--- | ---: | ---: |
| `first_render_done` | 73–75 ms | **63–64 ms** |
| `initial_status_ready` | 114–117 ms | **89–94 ms** |
| `prefetch_done` / `prefetch_joined` | —（同步打开）| 1 ms / 6 ms |

eager 恢复口径同条件：首帧 75–76 ms → 61–72 ms。
Linux 平台初始化仅约 4 ms，预取并行的遮蔽收益在此环境
接近于零，上述增益主要来自子进程削减与轮询退避；
macOS 平台初始化冷轮 233 ms，预取遮蔽空间显著更大，
实际收益以 Mac 复测为准，不以 Linux 数字推算。
优化后阶段分布（Linux warm）：`prefetch_joined` 约 5 ms，
`window_closure_enter` 约 60–63 ms，`workbench_new_done` 与
`first_render_done` 同毫秒。即剩余首帧时间几乎全部是平台
建窗（X11 窗口 + Vulkan surface，软件渲染环境），应用层
构造在 1 ms 量级；继续压首帧只能靠平台层或窗口创建方式，
不在应用代码可削减范围内。

### 优化后 Mac 复测（2026-12-13，同日第二轮）

启动优化（预取并行等四项）落地后同机复测，
`scripts/bench_gpui.sh --no-dmg`，双后端各 3 轮
（round 1 为构建后首次启动的 cold 口径，不进 warm 均值；
未做 `sudo purge`，不是纯冷启动）。恢复场景为 10 Tab
（`lazy_tabs=9`、`materialized_tabs=1`）。

| 指标 | 门禁 | `gpui-pre` | `gpui-fast` | 判定 |
| :--- | :--- | ---: | ---: | :--- |
| 热启动 `first_render_done`（warm 均值，n=2）| ≤ 220 ms | **244 ms**（244 / 244）| **233 ms**（235 / 232）| ❌ 未通过 |
| 冷轮 `first_render_done` | — | 296 ms | 246 ms | 参考 |
| warm 外部窗口检出均值 | — | 394 ms | 379 ms | 保守上界 |
| 10 Tab 稳态内存（eager，`phys_footprint`）| ≤ 50 MB | **44 MB** | **45 MB** | ✅ 通过 |
| 裸二进制 | — | — | 30,187,488 bytes | 参考 |

优化前 warm 为 267 ms（`gpui-fast`），本轮 233 ms，
改善 34 ms，但仍高于 220 ms 门禁 13 ms。滚动采样窗口
峰值内存 `gpui-pre` 56 MB / `gpui-fast` 58 MB，未做手动
连续滚动大 Diff 时为空闲口径，不与稳态口径混用。

启动阶段明细（冷轮，应用内埋点）：

| 阶段 | `gpui-pre` | `gpui-fast` | 段耗时（fast）|
| :--- | ---: | ---: | :--- |
| `main_enter` | 0 ms | 0 ms | — |
| `prefetch_done` | 15 ms | 16 ms | 预取与平台初始化并行 |
| `app_run_enter` | 131 ms | 114 ms | 114 ms（平台初始化）|
| `ui_kit_init_done` | 138 ms | 121 ms | 7 ms |
| `keys_and_menus_done` | 148 ms | 136 ms | 15 ms |
| `prefetch_joined` | 149 ms | 136 ms | 等待 0 ms（已遮住）|
| `window_closure_enter` | 287 ms | 236 ms | 100 ms（平台建窗）|
| `workbench_new_done` | 288 ms | 236 ms | <1 ms |
| `attach_repo_done` | 292 ms | 240 ms | 4 ms |
| `restore_tabs_done` | 292 ms | 241 ms | 1 ms |
| `window_opened` / `first_render_done` | 296 ms | 246 ms | 5 ms |
| `initial_status_ready` | 431 ms | 379 ms | 后台 git status |

剩余构成（fast 冷轮 246 ms）：平台初始化 114 ms +
平台建窗 100 ms 合计 214 ms（87%），应用层同步工作
（ui_kit 初始化、键位与菜单、Workbench 构造、仓库接入、
Tab 恢复）合计约 32 ms。窗口选项已核对：无毛玻璃
（`window_background` 为默认不透明）、标题栏为默认样式、
几何恢复只传 bounds，无可削减的窗口选项成本；建窗段
为 NSWindow + Metal surface 创建与任务调度。

在此基础上再落地两项（本轮复测之后，待下轮 Mac 复测）：

1. **渐进式加载**：首帧只呈现最小壳（主题底色、TabBar
   与面板骨架，占位 store，布局尺寸与最终一致），仓库
   接入与会话 Tab 恢复排到建窗任务之后异步填充。
   埋点口径随之区分：`first_render_done` 为壳首帧，
   新增 `content_ready` 为内容填充完成时刻，
   `initial_status_ready` 为业务数据就绪；三者分开报告，
   壳首帧不冒充完整就绪。
2. **原生菜单延迟安装**：菜单注册排到建窗任务之后，
   不再占首帧路径；快捷键绑定仍在开窗前同步注册，
   菜单出现前快捷键由全局绑定处理。

埋点同时细化：`app_constructed` 分开平台对象构造与
运行循环启动，`keys_done` / `menus_done` 分开键位与
菜单，`window_open_requested` 分开应用侧同步工作与
平台建窗。按本轮段耗时估算，两项合计可移出首帧路径
约 15–20 ms（菜单注册与仓库接入/Tab 恢复），warm
有望进入 220 ms 内，但以 Mac 复测为准，不预先判定
通过。若复测仍超门禁，剩余大头为平台初始化与建窗
（合计约 214 ms 冷轮口径），应用层可削减空间基本
耗尽，届时可选方案为：接受现状并在发布说明如实
标注、调整门禁口径（如按后端或冷热分开）、或投入
平台层（GPUI 后端）优化；门禁调整需单独决策，
不在此自行变更。

Linux 对照（无 GPU Linux VM、Xvfb + lavapipe，release，
打开 FlintEdit 仓库本身、无恢复 Tab，warm 4 轮）：壳首帧
`first_render_done` 61–63 ms（上一轮 63–64 ms），
`content_ready` 81–86 ms，`initial_status_ready`
89–94 ms。阶段分布：`app_constructed` 约 2 ms、
`app_run_enter` 约 4 ms、`window_open_requested` 约
5 ms、`window_closure_enter` 约 60–63 ms，即 Linux
剩余首帧仍几乎全部是平台建窗；菜单与内容填充任务在
首帧后约 19–20 ms 执行（任务调度间隔，Linux 上菜单
安装本身为空操作）。


## 十三、包体积构成与优化（2026-12-13）

语法高亮补齐后 macOS `.dmg` 实测 11,551,111 B
（11.02 MiB），超出 ≤ 11 MiB 门禁。构成核对：release
profile 已为 `opt-level=3` + fat LTO + `codegen-units=1` +
`strip="symbols"` + `panic="abort"`，无剩余开关收益；
Linux 二进制 `.rodata` 约 18.6 MB（语法表为主）、
`.text` 约 31 MB。图标 `FlintEdit.icns` 909,291 B 中
各尺寸 PNG 为真彩色，渐变背景使无损重压无收益。

优化（不改门禁、不裁剪语法覆盖）：

| 项 | 变化 | 收益 |
| :--- | :--- | ---: |
| 图标量化 | iconset + `assets/icons/` PNG 以 pngquant quality 85–98 量化，`.icns` 909,291 → 439,644 B | 约 −0.45 MiB（`.dmg` 内近等额） |
| `.dmg` 压缩级别 | UDZO 加 `-imagekey zlib-level=9` | 待真机实测，只增打包耗时 |
| Linux 压缩级别 | xz `-6` → `-9e`，脚本增加 ≤ 11 MiB 门禁判定 | 二进制 xz 11,092,880 → 10,696,828 B |

Linux 实测（云端 Linux VM，release 二进制 51,810,704 B）：
`FlintEdit-0.1.0-linux-x86_64.tar.xz` 10,710,120 B
（10.21 MiB）≤ 11 MiB ✅。macOS `.dmg` 按图标收益
估算约 10.6 MiB 以下（zlib-level=9 收益未计），
**待真机打包确认**，确认前不判定通过。

## 十四、内存构成与优化（2026-12-13）

口径先行：macOS 看 `footprint -p` 的 `phys_footprint`，
Linux 看 `/proc/<pid>/smaps_rollup` 的 PSS，`ps` RSS 只作参考。
三者算法不同（共享页分摊、压缩内存、文件映射页计入方式），
跨平台数字不可直接互比，门禁判定只在同平台同口径内成立。
本节 Linux 数字来自无 GPU VM（Xvfb + lavapipe 软件渲染），
含真 GPU 机器上不存在的软件渲染栈，只作构成与前后对比参考。

### 构成（Linux，10 Tab eager 恢复，稳态 PSS 约数）

| 构成 | PSS | 说明 |
| :--- | ---: | :--- |
| libLLVM + Mesa 驱动（lavapipe JIT） | 约 32–48 MB | 软件渲染独有，轮间随共享页分摊波动 |
| `/memfd:allocation`（wgpu 缓冲） | 约 26 MB | 软件渲染下为系统内存缓冲 |
| heap | 约 25–26 MB | 编辑器实体、高亮 query/语法树、索引与面板状态 |
| `flint` 二进制映射页 | 约 16 MB | `.text` 约 29 MB、`.rodata` 约 17 MB（语法表为主），按触碰页计入 |
| 字体与其它映射 | 约 3 MB | CJK 字体为大头 |

macOS 真机 `phys_footprint` 实测在 90–139 MB 区间
（采样时机与场景不同：刚启动、稳态、真实仓库），
与 Linux PSS 不是同一口径。50 MB 门禁在当前构成下
两个平台都不能判定通过；门禁重定需在优化后同口径
复测的基础上单独决策，本节不改门禁。

### 本轮优化

| 项 | 机制 | 收益口径 |
| :--- | :--- | :--- |
| 已保存文本指纹化 | Tab 不再保存一份完整已保存文本，只存长度 + 双哈希指纹；脏标记在编辑变更时重算，渲染路径不再逐帧拷贝比较全文 | 每 Tab 常驻少一份文件全文，大文件与多 Tab 时线性放大 |
| 编辑器实体上限 | 同时保留至多 6 个编辑器实体，干净的非激活 Tab 退回惰性占位（光标/滚动保留，内容重读磁盘）；脏 Tab 与草稿永不淘汰 | 打开几十个文件后常驻不再随 Tab 数线性增长；代价是被淘汰 Tab 的撤销栈与折叠状态释放 |
| 符号索引去重 | 倒排表只存文件键（`Arc<str>` 共享）+ 符号下标，不再克隆整份定义点 | 索引构建后定义点内存约减半（四条字符串不再双份） |

### 前后对比（Linux，同机同夹具）

`scripts/bench_gpui.sh --linux`，10 Tab eager 恢复，
12s 后采样 PSS：

| 指标 | 优化前 | 优化后 |
| :--- | ---: | ---: |
| 10 Tab 稳态 PSS | 156 MB | **151 MB** |
| warm 启动轮 PSS | 156 / 156 MB | 152 / 147 MB |
| heap（smaps 聚合） | 约 26.4 MB | 约 25.2 MB |
| warm `first_render_done` 均值 | 69 ms | 61 ms |

夹具文件以小文件为主，指纹化与实体上限的收益在真实
仓库（大文件、多 Tab 逐个点开）上大于夹具数字；
软件渲染栈的轮间波动（共享页分摊）也会掩盖数 MB
量级的堆收益。macOS 收益待真机同口径复测
（`footprint -p`，10 Tab 稳态与真实仓库各一轮），
复测前不宣称 Mac 内存达标，50 MB 门禁不自行变更。

## 十五、AI HTTP 与钥匙串选型实测（2026-12-14）

里程碑 0 探针（独立 scratch crate，release：fat LTO、
`codegen-units=1`、`strip`、`panic="abort"`，xz `-9e`）：

| 组合 | 二进制 xz | 相对空程序增量 |
| :--- | ---: | ---: |
| 空程序基线 | 124,036 B | — |
| ureq 3.6（`rustls-no-provider` + `rustls-webpki-roots`）+ rustls ring | 819,080 B | 约 695 KiB |
| 上行 + keyring 4.2（聚合 crate，含全部平台后端） | 1,347,880 B | 约 1.22 MiB |
| ureq + `platform-verifier`（系统信任根）+ HTTP/TLS 栈 `opt-level="z"` | 694,976 B | 约 571 KiB |

定版：

- HTTP 用 ureq 同步阻塞客户端（关默认特性），加密 provider
  显式装 ring，不引入 aws-lc-rs；信任根用
  `platform-verifier` 走系统信任库，不内嵌 Mozilla 根证书表。
  HTTP/TLS 栈（ureq、ureq-proto、rustls、rustls-webpki、ring）
  在 release profile 单独设 `opt-level="z"`：该栈不在渲染
  热路径，探针 xz 由 819,080 B 降至 694,976 B。
- 钥匙串不用 keyring 聚合 crate（增量约 0.53 MiB 且带入
  162 包依赖树），改平台原生最小实现且零新增包：macOS 用
  已在依赖树中的 `security-framework`，Linux 用已随平台层
  在树中的 `oo7`（Secret Service，async-std 后端）。
  语义不变：优先系统钥匙串，不可用时降级 0600 权限文件
  并在界面明示、可一键清除；`settings.json` 只存档案
  元数据与 key 引用，不落明文。

仓内实测（Linux x86_64，release 二进制 54,100,192 B）：
二进制 xz `-9e` 11,395,220 B（10.87 MiB）；按第十三节
整包与二进制 xz 的差值（13,292 B）估算
`FlintEdit-0.1.0-linux-x86_64.tar.xz` 约 11,408,512 B
（10.88 MiB）≤ 11 MiB ✅，余量约 126 KiB。macOS `.dmg`
待真机打包确认，确认前不判定通过；门禁不放宽。

## 十六、包体积门禁调整（2026-12-14）

现行包体积门禁由双平台 ≤ 11 MiB 调整为 **≤ 15 MiB**
（macOS `.dmg`、Linux `.tar.xz`）。`scripts/package_linux.sh`、
`scripts/package_macos.sh` 与 `scripts/bench_gpui.sh` 的判定值
与文案已同步，README、`docs/linux.md`、
`docs/FEATURE_AUDIT.md`、`docs/ROADMAP.md` 的现行口径一并
更新。此前各节的实测数字与当时门禁判定为历史记录，不改写。

归档预览落地后同日 Linux 实测（`bash scripts/package_linux.sh
--skip-appimage`，xz `-9e`）：release 二进制 54,507,056 B，
`FlintEdit-0.1.0-linux-x86_64.tar.xz` 11,525,744 B
（10.99 MiB）≤ 15 MiB ✅。deflate 解压复用依赖树中已有的
`flate2`（纯 Rust 后端），`Cargo.lock` 无新增包，仅
`flint-core` 增加一条依赖边。macOS `.dmg` 待真机打包确认。

## 十七、语法高亮扩充体积（2026-12-14）

Kotlin 专用 grammar 默认启用，并新增 Proto、CMake、Make、
Lua、GraphQL、Astro、Svelte、EJS、ERB、Zig、Diff、JSDoc、
Markdown 内联注入 grammar。SQL（表约 14 MB）、C#（约
5.6 MB）、Scala（约 4.1 MB）、PHP、Ruby、Elixir 的 grammar
表过大，不默认启用，走近似降级或纯文本。

Linux 实测（`bash scripts/package_linux.sh --skip-appimage`，
xz `-9e`）：release 二进制 61,741,104 B，
`FlintEdit-0.1.0-linux-x86_64.tar.xz` 11,868,404 B
（11.32 MiB）≤ 15 MiB ✅，较归档预览落地时（10.99 MiB）
增加约 0.33 MiB。macOS `.dmg` 待真机打包确认。

## 十八、macOS 真机复测（2026-12-15）

Apple Silicon Mac，release 构建（裸二进制 40.08 MiB），
`scripts/bench_gpui.sh` 口径（内存为 `footprint -p` 的
`phys_footprint`）。全量测试 849 通过。

| 指标 | 门禁 | 实测 | 判定 |
|---|---|---|---|
| 热启动 `first_render_done`（warm，n=3）| ≤ 220 ms | **151 / 154 / 160 ms** | ✅ 通过 |
| 10 Tab 稳态内存（惰性恢复，`phys_footprint`）| ≤ 50 MB | **43 / 48 / 48 MB** | ✅ 通过 |
| 10 Tab 稳态内存（eager 恢复，`phys_footprint`）| ≤ 50 MB | **49 MB** | ✅ 通过 |
| macOS `.dmg`（`scripts/package_macos.sh`）| ≤ 15 MiB | **11.09 MiB**，ad-hoc 签名校验有效 | ✅ 通过 |

此前 Linux 无 GPU VM 的 10 Tab 132 MB PSS 含约 40 MB
软件渲染栈，与 macOS `phys_footprint` 不是同一口径，
不可互比；真机 Linux 内存仍待复测。

## 十九、macOS 真机双后端复测（2026-12-22）

Apple Silicon Mac，v0.5.0 代码，`gpui-kit` 1.1.0，
`scripts/bench_gpui.sh` 全量口径（双后端各 3 轮，
round 1 为构建后首次启动的 cold 口径，不进 warm 均值；
未做 `sudo purge`，不是纯冷启动。内存为
`footprint -p` 的 `phys_footprint`，10 Tab 为 eager
恢复口径，12s 后采样）。

| 指标 | 门禁 | `gpui-pre` | `gpui-fast` | 判定 |
| :--- | :--- | ---: | ---: | :--- |
| 热启动 `first_render_done`（warm 均值，n=2）| ≤ 220 ms | **205 ms**（206 / 204）| **206 ms**（212 / 200）| ✅ 两者均通过 |
| 冷轮 `first_render_done` | — | 807 ms | 629 ms | 参考 |
| warm 外部窗口检出均值 | — | 392 ms | 399 ms | 保守上界 |
| 10 Tab 稳态内存（eager，`phys_footprint`）| ≤ 50 MB | **44 MB** | **79 MB** | pre ✅ 通过；fast ❌ 未通过 |
| `.dmg`（UDZO）| ≤ 15 MiB | **15,121,276 B**（约 14.42 MiB）| **16,096,988 B**（约 15.35 MiB）| pre ✅ 通过；fast ❌ 未通过 |

口径说明：本轮两个后端的 release 构建均出现
`rust-objcopy` strip 失败（工具链缺
`@rpath/libLLVM.dylib`），裸二进制未 strip
（pre 49,687,256 B、fast 51,770,440 B），
`.dmg` 内含未 strip 二进制，绝对值高于正式发布包，
不作发布包体积判读；同条件双后端相对对比仍成立。
滚动采样窗口峰值 pre 80 MB / fast 56 MB，未做手动
连续滚动大 Diff 时为空闲口径，不与稳态口径混用。

**结论：默认后端继续用 `gpui-pre`。** 热启动两者
无实质差异（205 vs 206 ms，差值远小于轮间抖动），
10 Tab 内存 pre 44 MB 明显低于 fast 79 MB，
`.dmg` pre 过门禁而 fast 超门禁。与第七节、
第十二节的双后端结论一致：`gpui-fast` 不提供
启动优势，内存与包体反而更差，不切换。

## 二十、后端定版：只测 `gpui-pre`（2026-12-22）

第十九节复测后定版：放弃 `gpui-fast`，官方 `gpui 0.3.0`
（`gpui-pre`）为唯一后端。此后：

- `scripts/bench_gpui.sh` 只构建并测量 `gpui-pre` 一轮
  （macOS 全量：3 轮启动 + 10 Tab + `.dmg`；`--linux`
  同理只测该后端），不再做双后端对比，产物用默认
  `target/`。
- `flint-app` 的 `gpui-fast` feature 及代码中的对应
  `cfg` 分支已移除，没有切换入口。
- 本文件第七、十二、十九节等双后端数字保留为选型
  决策记录；后续基准只更新 `gpui-pre` 的数字。
