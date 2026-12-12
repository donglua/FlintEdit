# FlintEdit 功能对齐审计

- 日期：2026-12-12
- 审计 head：`caac02cb401e80d17f03064b52b849f1085bd2ddfdc1968ec8de214c31a0144b`
- 结论先行：**功能未完全对齐，v0.1.0 发布标准未达成。** 核心编辑与 Git 工作流（编辑保存、Diff、行级暂存、提交、分支切换、Stash、拓扑图、Blame、单文件/非 Git 目录/Untitled）在 Linux 实机可用；但 JetGit README 宣称的多项功能缺失或只有部分实现，macOS 整体未验证，内存门禁未通过。

## 审计方法

两个基准逐项对照：

1. JetGit README 功能宣称（本地 clone 只读，未运行其代码）。
2. RFC-001 正文承诺（附录 A–H 为后续决策，冲突时以附录为准并注明）。

每项先查代码入口（action/快捷键/UI/core 逻辑），再在 instabox Linux 机器（Xfce + Xvfb、Mesa 软件渲染、深色主题）上用演示仓库真操作验证：改文件保存、Quick Open、全局搜索、行级暂存、提交、Fetch/Pull/Push、分支切换与合并冲突、Stash Pop、拓扑图与右键菜单、Blame、文件历史、单文件/非 Git 目录/Untitled 启动。截图存证在本机 `~/workspace/flintedit-audit-*.png`（未入仓）。

判定四档：✅ 实机验证能用 / ⚠️ 有但有问题或未真执行 / ❌ 缺失或不能用 / ❓ 没验到（注明原因）。

说明：本地 staging 缺图标二进制（仓库里已入仓，staging 未同步），不影响功能判定；app 代码自 `658ed19b` 后无变更，实机二进制与审计 head 的 app 代码一致。

## 汇总

共 42 项：✅ 5 / ⚠️ 28 / ❌ 6 / ❓ 3（macOS 专属另见下节）。

## 逐项判定

| # | 功能 | 判定 | 证据与差距 |
|---|---|---|---|
| 1 | 目录树 | ⚠️ | 实机展开、M/U 标记正常；但全仓扫描非按需懒加载（上限 20000），无 `.gitignore` 忽略切换，最近仓库只有数据层无 UI 入口 |
| 2 | 代码编辑、保存、语法高亮 | ✅ | 实机编辑保存成功（状态栏提示）；Rust 高亮正常。`Cmd+F` 查找替换、括号匹配依赖 gpui-kit 内建，本仓无绑定，代码侧无法证实；高亮缺 Dart/Groovy/Gradle/XML/HTML/CSS，Kotlin 默认关 |
| 3 | Quick Open | ⚠️ | `Ctrl+P` 实机可用；JetGit 的 `Cmd+Shift+O` 未绑 |
| 4 | 全局搜索 | ⚠️ | `Ctrl+Shift+F` 实机命中并直达；但焦点在编辑器时第一次按键未打开（焦点敏感）；后缀过滤只有 core 字段无 UI；无搜索替换（JetGit README 亦未宣称替换） |
| 5 | 文件管理（新建/重命名/删除/Finder 定位） | ❌ | 文件树只有打开文件事件；`reveal_in_file_manager` 为无调用方死代码 |
| 6 | 多标签编辑器 | ⚠️ | 标签、主题三档正常；无预览/固定标签；外部文件变更只有 Git 状态刷新，无缓冲区重载与冲突提示 |
| 7 | 符号跳转 Go to Definition | ⚠️ | 点击/F12/多候选代码齐全（本轮未实机点选）；无悬停预览；符号大纲有 core 代码无 UI 入口 |
| 8 | Markdown Source/Split/Preview | ❌ | 只有源码高亮，无预览/分栏/渲染 |
| 9 | 变更树 | ⚠️ | 实机 Staged/Unstaged 分组、目录层级正常；与 JetGit 的 Changes/Unversioned 分组语义不同；无目录折叠、无三态勾选、无右键菜单（行内按钮） |
| 10 | 文件/Hunk/行级局部提交 | ⚠️ | 行勾选暂存实机可用，但删/增行不自动配对：只勾删除行会把删除单独暂存、提交出缺行代码；机制是真实 index 暂存，无 JetGit 的临时 `GIT_INDEX_FILE` 免手动暂存语义 |
| 11 | 提交流程 | ⚠️ | 提交、Amend、Conventional 前缀实机可用；缺 Amend 自动回填、提交信息历史复用、Commit and Push；Commit 键位 `Ctrl+Enter`（JetGit `Cmd+K`） |
| 12 | Diff 双模式与变更跳转 | ✅ | Side-by-Side/Unified、hunk 头真实范围、Stage/Rollback Hunk 实机正常 |
| 13 | 可编辑 Diff | ⚠️ | 原地编辑模式实机打开、编辑区同步；但重载时勾选状态被清空，不保留未变动 hunk 勾选 |
| 14 | Diff 非文本处理 | ❌ | 无二进制/大文件信息卡片，无图片对比预览 |
| 15 | 分支弹窗 | ⚠️ | 切换/新建/删除/合并/变基实机切换成功；远程分支不在列表（只查 `refs/heads`）；弹窗未锚定触发点（居中遮罩） |
| 16 | 标签管理 | ⚠️ | 创建/查看/推送/删除代码齐全、拓扑图显示 tag；标签弹窗入口仅 macOS 菜单，Linux 无打开入口（仅 Git Log 右键打标签） |
| 17 | Rebase 工作流 | ⚠️ | 分支弹窗变基、冲突态禁止提交、Continue/Abort 横幅代码齐全；Git Log 右键无变基项；本轮未实机跑完整 rebase 冲突流 |
| 18 | Fetch / Push | ⚠️ | Fetch 实机执行；Push 被拒（behind）时状态栏明确报错；Push 成功路径本轮未验（演示仓库分叉）；Push 预览对话框代码齐全，`-u` 为自动设置无勾选 |
| 19 | Pull | ⚠️ | 分叉时 plain `git pull` 直接失败（`divergent branches` 需指定策略），错误有提示但功能不可用；Pull Rebase 模式 core 有、UI 固定 Merge 且无入口；设置无默认 Pull 策略 |
| 20 | 分支与修订比较 | ❌ | 无 merge-base 变更文件、无 Range Diff |
| 21 | 仓库状态横幅与 `git init` | ✅ | Merge 进行中横幅、冲突标记、非 Git 目录初始化横幅实机正常 |
| 22 | Cherry-Pick / Revert | ⚠️ | Git Log 右键菜单实机可见，core 逻辑齐全（合并提交 `-m 1`）；本轮未真执行 |
| 23 | Reset | ⚠️ | UI 只有 Mixed（保留改动）/Hard（丢弃改动），core 的 Soft 无 UI 入口，无三档术语说明 |
| 24 | Stash | ⚠️ | 列表、Apply/Pop/Drop 实机 Pop 成功；预览是拍平单 Diff 非文件树；Commit 面板无快捷入口 |
| 25 | Git Log 拓扑图 | ⚠️ | 泳道拓扑、分支/tag/stash 引用、关键词过滤实机正常；形态是中心面板非底部抽屉；无分支选择器；方向键导航无 |
| 26 | 提交详情 | ⚠️ | 点击提交右侧文件列表与变更统计；无完整提交信息（body/日期），文件列表非文件树，详情区窄且曾显示上一提交的变更 |
| 27 | 文件历史 | ⚠️ | `Ctrl+Shift+H` 实机打开、`--follow` 穿透重命名；入口只有当前文件快捷键/菜单，无目录历史，项目树/标签页无入口 |
| 28 | Blame | ⚠️ | `Ctrl+Shift+B` 实机显示逐行短 oid 与作者；无工具栏开关、无分组合并/新旧着色/日期、未提交行无 `Local` 标记；点击 Blame 行跳转提交缺失 |
| 29 | 三方冲突合并工具 | ⚠️ | 三栏 MergeView 代码齐全、逐块接受与标记已解决逻辑存在；但本轮实机从变更面板/文件树点击冲突文件均未打开三方视图（停留在空 Diff），入口不可达或状态依赖未明；逐块「忽略」操作缺失 |
| 30 | 多窗口与仓库会话 | ⚠️ | 多窗口注册表与防重复开窗代码齐全；无 `Cmd+N` 新建窗口；重启不恢复上次窗口（README 的「恢复上次窗口」宣称与代码注释矛盾）；会话只恢复标签/活动/草稿，不含展开目录与布局 |
| 31 | 关闭与退出 | ⚠️ | 一律刷盘放行、不弹二次确认（草稿落盘设计，与 JetGit 行为不同） |
| 32 | 拖拽打开 | ❌ | 无 drag/drop 处理代码 |
| 33 | CLI `flint <file>/<dir>`/无参 | ⚠️ | 单文件、目录、无参（cwd）实机可用；只吃第一个参数；设置内一键安装/卸载启动器缺失 |
| 34 | 单文件 / 非 Git 目录 / Untitled | ✅ | 三种启动实机正常，非 Git 时 Git 面板与分支胶囊自动收起 |
| 35 | NavRail 顺序、角标、统一 40px TabBar、面板头 | ✅ | 实机与效果图对齐；Linux 轨上快捷键小字仍显示 `⌘` 而实际为 Ctrl |
| 36 | 主题跟随系统、深浅双主题、Settings 模态窗 | ✅ | 深色实机、Settings 模态窗居中、主题/字号持久化；WCAG AA 有单测 |
| 37 | 架构约束 | ⚠️ | `workbench/`、`views/` 不直接用 gpui_kit ✅；`ui_kit/editor_host.rs` 仍依赖 flint-core 文本/符号类型（附录 B 已知）；`crates/flint-ui` 未抽取 |
| 38 | Linux 一等兼容 | ⚠️ | app_id 三处一致、`.tar.xz` 打包实测 10.27MiB；Wayland/X11 靠上游默认无显式保证，验收清单未跑；无 CI，glibc 方案三选一未决策 |
| 39 | AI 扩展插槽 | ❌ | RFC 预留的 `Option<AnyElement>` 插槽不存在 |
| 40 | 文档宣称一致性 | ⚠️ | 总体克制（CHANGELOG 明记未发布）；但 README「恢复上次窗口」与代码矛盾，README 待验证清单、CHANGELOG Known gaps、linux.md 多处过期 |
| 41 | 图标与 LICENSE | ✅ | 图标全套已入仓；MIT OR Apache-2.0 双许可落地。图标增量 <100KB 从未实测 |
| 42 | 测试基线 | ✅ | Linux 实机 flint-core 229 + flint-app 371 全绿（上一轮实测，本轮未重跑） |

## macOS 专属（全部 ❓ 待 Mac 实机）

- Overlay Titlebar、红绿灯定位、左侧留白：代码里无 `appears_transparent`/`traffic_light_position`，Phase 0 探针从未跑
- 毛玻璃/vibrancy：默认关、无透明背景设置（附录 D 决策），未验证
- `.dmg` 打包：仓内无 Info.plist、无 package_macos 脚本；9.92MiB 数字来自仓外脚本
- 中英文 IME（Fcitx5/IBus 同理未验收）
- Dock 图标拖拽、Finder「打开方式」、关窗后 Dock 唤起：无处理代码
- 5 张视觉对照基线：未入仓

## 性能门禁现状

| 指标 | 门禁 | 实测 | 判定 |
|---|---|---|---|
| 热启动 | ≤220ms | 115ms（instabox 无 GPU VM，软件渲染） | ✅ 参考值通过 |
| 10 Tab 内存 | ≤50MB | 132MB PSS（扣软件渲染栈仍 ~90MB 量级） | ❌ 未通过，真机待复测；口径决定暂不动 |
| 包体积 macOS `.dmg` | ≤11MiB | 约 9.92MiB（仓外脚本数字） | ⚠️ 待 Mac 实测回填 |
| 包体积 Linux `.tar.xz` | ≤11MiB | 10.27MiB 实测 | ✅ |

## v0.1.0 前必须补的项（建议）

按「用户第一天就会撞上」排序：

1. **Pull 分叉失败**：plain `git pull` 在未配置策略的仓库直接失败。至少显式 `--no-rebase` 或提供 Merge/Rebase 选择，并补默认 Pull 策略设置。
2. **合并解决器入口**：冲突文件点击打不开三方视图（本轮复现），需定位并修复入口。
3. **行级暂存配对**：删/增行不自动配对会提交出缺行代码，需配对勾选或提交前校验。
4. **文件管理基本操作**：新建/重命名/删除文件缺失，编辑器日常使用硬伤。
5. **macOS 实机验证**：Overlay 探针、`.dmg` 打包、IME、视觉基线；没有 Mac 验证不应发 macOS 包。
6. **内存门禁**：真 GPU 机器复测后定口径或优化；当前 132MB 与 50MB 门禁差距过大。
7. **文档修正**：README 恢复窗口宣称与过期清单，避免发布时误导用户。

可延后（不阻塞 0.1.0，但应在发布说明中如实标注）：Markdown 预览、分支比较、Diff 图片预览、拖拽打开、Commit and Push、Reset Soft 入口、远程分支列表、标签 Linux 入口、全局搜索替换、AI 插槽、CI。

## 审计中发现的小问题（未修，记录待定）

- 全局搜索快捷键焦点敏感：编辑器聚焦时第一次 `Ctrl+Shift+F` 未打开。
- 提交详情区曾显示上一提交的变更统计（疑似未刷新）。
- Linux NavRail 快捷键小字显示 `⌘`，实际绑定为 Ctrl。
- 编辑器背景纯黑，与面板深灰表面层级不一致。
- 状态栏失败提示会残留上一条命令的错误文案。
