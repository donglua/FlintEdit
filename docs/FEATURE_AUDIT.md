# FlintEdit 功能对齐审计

> **状态：历史审计（2026-12-12）。** 本文为 v0.1.0 发布前的对齐审计记录，结论已被 v0.1.0–v0.3.0 的实际发布取代，保留原文作历史记录，不再更新；现行功能与验证状态见 README 与 CHANGELOG。

- 日期：2026-12-12（初审）；修复批次 1–4 后更新至 head `df2b88d5795ea30abeefd7c724050e7a577550d6c886d2857f4e6d3fe03a8aa9`
- 初审 head：`caac02cb401e80d17f03064b52b849f1085bd2ddfdc1968ec8de214c31a0144b`
- 结论先行：**功能仍未完全对齐，v0.1.0 发布标准未达成，v0.1.0 未发布。** 初审的「第一天就会撞上」五项（Pull 分叉、合并解决器入口、行级暂存配对、文件管理基本操作、文档过期）已在批次 1–4 修复；核心编辑与 Git 工作流（编辑保存、Diff、行级暂存、提交流、分支含远程、标签、Stash、Git Log 抽屉、Blame、多窗口与重启恢复、单文件/非 Git 目录/Untitled）在 Linux 可用。仍阻塞发布的是 macOS 整体未验证与内存门禁未通过；另有 2 项功能缺失、25 项部分实现（见逐项判定）。

## 审计方法

两个基准逐项对照：

1. JetGit README 功能宣称（本地 clone 只读，未运行其代码）。
2. RFC-001 正文承诺（附录 A–H 为后续决策，冲突时以附录为准并注明）。

每项先查代码入口（action/快捷键/UI/core 逻辑），再在 云端 Linux 机器（Xfce + Xvfb、Mesa 软件渲染、深色主题）上用演示仓库真操作验证：改文件保存、Quick Open、全局搜索、行级暂存、提交、Fetch/Pull/Push、分支切换与合并冲突、Stash Pop、拓扑图与右键菜单、Blame、文件历史、单文件/非 Git 目录/Untitled 启动。截图存证未入仓。

判定四档：✅ 实机验证能用 / ⚠️ 有但有问题或未真执行 / ❌ 缺失或不能用 / ❓ 没验到（注明原因）。

说明：本地 staging 缺图标二进制（仓库里已入仓，staging 未同步），不影响功能判定。批次 1–4 的实机验证在 Linux（云端 Linux Xfce + Xvfb 与本机 Xvfb + Mesa lavapipe）完成，截图存证未入仓。

## 汇总

共 42 项：✅ 15 / ⚠️ 25 / ❌ 2（macOS 专属另见下节，全部 ❓）。初审汇总曾误记 ✅ 5，按逐项表实数初审为 ✅ 8 / ⚠️ 28 / ❌ 6，本次一并纠正。

## 逐项判定

| # | 功能 | 判定 | 证据与差距 |
|---|---|---|---|
| 1 | 目录树 | ⚠️ | 实机展开、M/U 标记正常；但全仓扫描非按需懒加载（上限 20000），无 `.gitignore` 忽略切换，最近仓库只有数据层无 UI 入口 |
| 2 | 代码编辑、保存、语法高亮 | ✅ | 实机编辑保存成功（状态栏提示）；Rust 高亮正常。`Cmd+F` 查找替换、括号匹配依赖 gpui-kit 内建，本仓无绑定，代码侧无法证实；高亮覆盖 Rust/TS/TSX/JS/Python/Java/Swift/Go/C/C++/HTML/CSS/JSON/TOML/YAML/Shell/Markdown，ETS 按 TS、XML 按 HTML、Groovy/Gradle 与 Kotlin（默认）按 Java 降级上色，Kotlin 专用 grammar 为可选 feature；Dart 仍纯文本 |
| 3 | Quick Open | ⚠️ | `Ctrl+P` 实机可用；JetGit 的 `Cmd+Shift+O` 未绑 |
| 4 | 全局搜索 | ⚠️ | `Ctrl+Shift+F` 实机命中并直达，编辑器聚焦时第一次按键可打开、Esc 可关闭（批次 2 修复焦点敏感）；后缀过滤只有 core 字段无 UI；无搜索替换（JetGit README 亦未宣称替换） |
| 5 | 文件管理（新建/重命名/删除/Finder 定位） | ⚠️ | 文件树右键新建文件 / 文件夹、重命名、删除（带确认，同步清理 Tab 与展开记录）已落地（批次 1–2）；Finder / 文件管理器定位仍无 UI 入口，`reveal_in_file_manager` 为无调用方死代码 |
| 6 | 多标签编辑器 | ⚠️ | 标签、主题三档正常；无预览/固定标签；外部文件变更只有 Git 状态刷新，无缓冲区重载与冲突提示 |
| 7 | 符号跳转 Go to Definition | ⚠️ | 点击/F12/多候选代码齐全（本轮未实机点选）；无悬停预览；符号大纲有 core 代码无 UI 入口 |
| 8 | Markdown Source/Split/Preview | ⚠️ | 三模式已落地（TabBar 分段控件、`Ctrl+Shift+V` 循环切换、视图菜单入口，Split 编辑实时刷新，Linux 深浅主题截图验证）；零依赖手写解析器（flint-core），常用语法渲染。本地图片按文件目录解析相对路径真加载（远程图片不发起网络请求、只画占位）。预览链接可点击（本地文档按当前文档目录解析、新 Tab 打开、锚点定位标题行；外部链接交系统默认程序；未知 scheme 不执行）。限制：非完整 CommonMark（链接引用定义/脚注/公式/Mermaid 降级文本）、解析上限 1 MiB；macOS 未验证 |
| 9 | 变更树 | ⚠️ | 实机 Staged/Unstaged 分组、目录层级正常；与 JetGit 的 Changes/Unversioned 分组语义不同；无目录折叠、无三态勾选、无右键菜单（行内按钮） |
| 10 | 文件/Hunk/行级局部提交 | ⚠️ | 行勾选暂存实机可用，删 / 增行勾选自动配对（批次 1–2 修复只勾删除行暂存出缺行代码）；机制仍是真实 index 暂存，无 JetGit 的临时 `GIT_INDEX_FILE` 免手动暂存语义 |
| 11 | 提交流程 | ✅ | 提交、Amend（勾选自动回填上次完整信息、取消恢复原草稿）、提交信息历史（`git log` 最近 20 条点击回填）、Commit & Push（Push 失败提示提交保留在本地）均已落地（批次 3）；Commit 键位 `Ctrl+Enter` 与 `Ctrl+K`（macOS 为 `Cmd+Enter` / `Cmd+K`） |
| 12 | Diff 双模式与变更跳转 | ✅ | Side-by-Side/Unified、hunk 头真实范围、Stage/Rollback Hunk 实机正常 |
| 13 | 可编辑 Diff | ⚠️ | 原地编辑模式实机打开、编辑区同步；但重载时勾选状态被清空，不保留未变动 hunk 勾选 |
| 14 | Diff 非文本处理 | ⚠️ | 二进制文件打开为信息卡（魔数格式、大小、512 字节十六进制预览）；`.jar`/`.apk`/`.aar`/`.zip` 打开为归档 Tab（摘要卡 + 条目列表 + 文本预览，ZIP64/路径穿越/畸形输入有界处理，Linux 深浅主题截图验证）；二进制 Diff 显示旧/新两侧，图片前后视觉对比（32 MiB 上限）、其余信息与十六进制对比。Linux 编译与核心单测验证，GUI 截图与 macOS 未验证；大文件信息卡未做 |
| 15 | 分支弹窗 | ⚠️ | 切换/新建/删除/合并/变基实机切换成功；远程分支已入列表并可 track-switch（批次 3）；弹窗未锚定触发点（居中遮罩） |
| 16 | 标签管理 | ⚠️ | 创建/查看/推送/删除代码齐全、拓扑图显示 tag；分支胶囊旁常驻「标签」入口，两平台均可打开标签弹窗（批次 3），另有 Git Log 右键打标签；全流程实机覆盖不完整 |
| 17 | Rebase 工作流 | ⚠️ | 分支弹窗变基、冲突态禁止提交、Continue/Abort 横幅代码齐全；Git Log 右键无变基项；本轮未实机跑完整 rebase 冲突流 |
| 18 | Fetch / Push | ⚠️ | Fetch 实机执行；Push 被拒（behind）时状态栏明确报错；Push 成功路径本轮未验（演示仓库分叉）；Push 预览对话框代码齐全，`-u` 为自动设置无勾选 |
| 19 | Pull | ✅ | 显式 Pull 策略，不再依赖仓库 `pull.rebase` 配置，分叉可拉取；默认 Merge，Settings 可切 Rebase 并持久化（批次 1），两策略实机验证 |
| 20 | 分支与修订比较 | ❌ | 无 merge-base 变更文件、无 Range Diff |
| 21 | 仓库状态横幅与 `git init` | ✅ | Merge 进行中横幅、冲突标记、非 Git 目录初始化横幅实机正常 |
| 22 | Cherry-Pick / Revert | ✅ | Git Log 右键菜单入口，core 逻辑齐全（合并提交 `-m 1`）；批次 3 已在演示仓库实机执行验证 |
| 23 | Reset | ✅ | 提交右键菜单三档齐全：Soft（改动回暂存区）/ Mixed（回未暂存）/ Hard（丢弃，仍有确认）（批次 3–4），实机验证 |
| 24 | Stash | ⚠️ | 列表、Apply/Pop/Drop 实机 Pop 成功；预览是拍平单 Diff 非文件树；Commit 面板无快捷入口 |
| 25 | Git Log 拓扑图 | ✅ | 底部抽屉形态（与命令日志互斥，编辑器留在中心），泳道拓扑、分支/tag/stash 引用、关键词过滤、分支选择器（全部引用 + 本地 / 远程分支）、方向键移动选择（批次 4）；文件历史共用抽屉 |
| 26 | 提交详情 | ✅ | 完整提交信息（body）、作者与日期、按目录分组的文件列表与变更统计（批次 4）；详情随选中提交同步刷新（批次 2 修复曾显示上一提交变更） |
| 27 | 文件历史 | ⚠️ | `Ctrl+Shift+H` 实机打开、`--follow` 穿透重命名；入口只有当前文件快捷键/菜单，无目录历史，项目树/标签页无入口 |
| 28 | Blame | ✅ | `Ctrl+Shift+B` 逐行短 oid 与作者，按提交分组交替着色，未提交行 `Local` 标记，点击 Blame 行在底部抽屉打开对应提交（批次 4，Linux 实机验证）；无工具栏开关 |
| 29 | 三方冲突合并工具 | ⚠️ | 点击冲突文件打开三方合并解决器已修复并实机验证（批次 1，双入口）；三栏 MergeView、逐块逐侧采纳（» / «）与忽略（×）可用，只处理一侧为部分解决、两侧都忽略保留 Base，箭头 / 文字样式可在 Settings → Git 配置；新操作待 Mac 实机确认 |
| 30 | 多窗口与仓库会话 | ⚠️ | `Ctrl+N` / 文件菜单新建空窗口、退出保存全部仓库窗口、单独关窗移出恢复列表、无参数启动恢复仓库窗口（几何/Tab/展开目录/左栏面板）已落地（批次 4）；关窗与退出恢复列表、展开目录与左栏面板有单测，`Ctrl+N` 与退出落盘已 Linux GUI 验证；两个仓库窗口的退出→重启完整 GUI 循环待复验，macOS `Cmd+N` 待实机；非仓库窗口不进恢复列表 |
| 31 | 关闭与退出 | ⚠️ | 一律刷盘放行、不弹二次确认（草稿落盘设计，与 JetGit 行为不同） |
| 32 | 拖拽打开 | ⚠️ | 外部文件/文件夹拖入窗口：文件夹按打开仓库处理，文件开 Tab（图片走预览 Tab），工作区外文件以父目录为根；拖拽悬停高亮。分类逻辑有单测、Linux 编译验证，真实拖放 GUI 与 macOS 未验证 |
| 33 | CLI `flint <file>/<dir>`/无参 | ⚠️ | 单文件、目录实机可用；无参先恢复上次仓库窗口、无可恢复窗口时回退 cwd（批次 4）；只吃第一个参数；设置内一键安装/卸载启动器缺失 |
| 34 | 单文件 / 非 Git 目录 / Untitled | ✅ | 三种启动实机正常，非 Git 时 Git 面板与分支胶囊自动收起 |
| 35 | NavRail 顺序、角标、统一 40px TabBar、面板头 | ✅ | 实机与效果图对齐；轨上只画图标 + 英文标签，不显示快捷键小字（批次 3），快捷键保留在菜单标注与键位绑定 |
| 36 | 主题跟随系统、深浅双主题、Settings 模态窗 | ✅ | 深色实机、Settings 模态窗居中、主题/字号持久化；WCAG AA 有单测 |
| 37 | 架构约束 | ⚠️ | `workbench/`、`views/` 不直接用 gpui_kit ✅；`ui_kit/editor_host.rs` 仍依赖 flint-core 文本/符号类型（附录 B 已知）；`crates/flint-ui` 未抽取 |
| 38 | Linux 一等兼容 | ⚠️ | app_id 三处一致、`.tar.xz` 打包实测 10.27 MiB、Xvfb + lavapipe GUI 可用；Wayland/X11 桌面验收清单未跑（字体/IME/portal/Vulkan/inotify/WM 快捷键/任务栏图标）；无 CI，glibc 方案三选一未决策 |
| 39 | AI 扩展插槽 | ❌ | RFC 预留的 `Option<AnyElement>` 插槽不存在 |
| 40 | 文档宣称一致性 | ⚠️ | README、CHANGELOG、本审计已更新到批次 4 状态（恢复窗口宣称已与代码一致，验证状态分 Linux 已验证 / macOS 未验证如实标注）；`docs/linux.md` 仍有过期表述待同步 |
| 41 | 图标与 LICENSE | ✅ | 图标全套已入仓；MIT OR Apache-2.0 双许可落地。图标增量 <100KB 从未实测 |
| 42 | 测试基线 | ✅ | Linux 实测 flint-core 243 passed、flint-app 410 个测试（批次 4 后）；符号索引计时用例在高负载下曾贴 2 秒上限抖动，单跑通过 |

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
| 热启动 | ≤220ms | 151 / 154 / 160ms（macOS 真机，2026-12-15）；115ms（Linux 无 GPU VM 参考值） | ✅ 通过 |
| 10 Tab 内存 | ≤50MB | 43–49MB `phys_footprint`（macOS 真机，惰性 43 / 48 / 48MB、eager 49MB，2026-12-15）；Linux 无 GPU VM 132MB PSS 不可互比 | ✅ 通过（macOS 口径） |
| 包体积 macOS `.dmg` | ≤15MiB | 11.09MiB（macOS 真机打包实测，2026-12-15，签名校验有效） | ✅ |
| 包体积 Linux `.tar.xz` | ≤15MiB | 10.99MiB 实测（2026-12-14） | ✅ |

## 修复批次进度（初审后）

- **批次 1**：Pull 显式策略（默认 Merge、Settings 可切 Rebase）、合并解决器双入口、行级暂存删 / 增配对、Settings 模态遮罩覆盖整窗。
- **批次 2**：文件树右键新建 / 重命名 / 删除确认、全局搜索焦点与 Esc、提交详情同步、外部变更后树字形与 Stash 角标刷新、失败文案清理、非 macOS 快捷键提示显示 Ctrl。
- **批次 3**：提交流补齐（Amend 回填、提交信息历史、Commit & Push）、远程分支列表与 track-switch、标签入口（分支胶囊旁）、NavRail 去快捷键小字。
- **批次 4**：Git Log 底部抽屉 + 分支选择器 + 方向键 + 提交详情补全、Reset Soft、Cherry-Pick / Revert 实机验证、Blame 分组着色 / `Local` 标记 / 点击跳转、多窗口 `Ctrl+N`（macOS `Cmd+N` 代码分支）与重启恢复（展开目录与左栏面板）。

## v0.1.0 前必须补的项（剩余）

1. **macOS 实机验证**：构建运行、`Cmd+N` 与菜单、Overlay Titlebar 探针、`.dmg` 打包（Info.plist 与打包脚本）、IME、视觉基线；没有 Mac 验证不应发 macOS 包。
2. **内存门禁**：2026-12-15 macOS 真机复测 43–49 MB（`phys_footprint`）已通过 ≤ 50 MB；Linux 无 GPU VM 的 132 MB PSS 含软件渲染栈，与 macOS 口径不可互比，真机 Linux 仍待复测。
3. **Linux 桌面验收**：Wayland / X11 各一遍清单（字体、IME、xdg-desktop-portal、Vulkan、inotify、WM 快捷键、任务栏图标）。
4. **两个仓库窗口退出 → 无参数重启恢复**完整 GUI 循环复验（逻辑已有单测，`Ctrl+N` 与退出落盘已 GUI 验证）。

可延后（不阻塞 0.1.0，但应在发布说明中如实标注）：分支与修订比较、全局搜索替换、AI 插槽、Finder 定位入口。

## 审计中发现的小问题

已修复（批次 2–3）：全局搜索焦点敏感、提交详情显示上一提交变更、Linux NavRail 快捷键小字显示 `⌘`（现轨上不显示快捷键小字）、状态栏失败文案残留。

仍记录待定：

- 编辑器背景纯黑，与面板深灰表面层级不一致。
- 符号索引计时单测贴 2 秒上限，高负载下抖动。
