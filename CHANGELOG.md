# Changelog

## [Unreleased]

## [0.9.0] - 2026-12-31

### Changed

- **gpui-kit 升至 1.2.0**：随之白得编辑器正则搜索的
  捕获组替换（替换框可用 $1 等引用捕获组）；官方 gpui
  后端仍为 0.3.0，FlintEdit 用到的公开 API 无移除。

### Fixed

- **对话框键盘安全**：删除文件确认框打开后回车不再
  直接确认删除（打开即聚焦 Cancel），对话框按钮补
  tab_stop、忽略长按 Enter / Space 的重复触发，并补
  按下态反馈。
- **Quick Open**：文件扫描跳过 Android 构建缓存目录；
  隐藏路径在候选排序中降权，不再压过正常文件。
- **Diff / Markdown 滚动轴**：Diff 嵌套列表与横向
  滚动容器限制滚动轴、切换文件时重置横向偏移；
  Markdown 预览与代码块同样限制滚动轴。

## [0.8.0] - 2026-12-29

### Added

- **Git 操作常驻横幅**：merge / rebase / cherry-pick /
  revert 进行中时，主窗口顶部常驻横幅显示操作类型、
  来源 ref 与冲突文件数；有冲突时直达冲突解决框，
  冲突解完后引导去 Changes 面板走既有流程完成操作。
- **QuickLook 预览（macOS）**：二进制文件（PDF、音视频、
  Office 文档、字体、磁盘镜像等）打开后直接以系统
  QLPreviewView 原生预览，不再只显示兜底页；预览创建失败
  时仍回落到原兜底页与十六进制预览。Linux 行为不变。

### Changed

- **合并引擎重写**：行级 diff 的变更边界按空行锚点对齐，
  变更块不再滑向错误一侧；区域构建支持空白策略
  （Exact / Trim / Ignore，默认 Exact、既有行为不变）；
  冲突区域可算词级 diff（中文按字切分）。

## [0.7.0] - 2026-12-25

### Added

- **合并冲突框重设计**：冲突解决改为模态三栏（当前分支 /
  Result / Theirs），标题带文件路径，顶栏跳冲突、批量采纳
  非冲突改动、撤销与 changes / conflicts 计数；每块冲突在
  沟槽以 `»` / `«` 逐侧采纳、`×` 忽略，可改选另一侧，
  双侧忽略保留原文，自动区改动可忽略再批量恢复；Result
  可手动编辑并算解决，未解决时 Apply 禁用，Apply 写回
  结果并标记冲突已解决。采纳样式可在 Settings → Git
  切箭头 / 文字。右栏暂显示 Theirs，三栏暂无语法高亮。
- **HEIC/HEIF 预览**：macOS 经系统 ImageIO 解码，iPhone
  照片直接打开，含 EXIF 方向校正，最长边上限 4096 px；
  Linux 显示占位提示与图片尺寸。
- **预览兜底页**：不支持的类型、二进制、图片解码失败、
  超大文件与归档 / Diff 预览失败统一为空状态，显示解码后
  文件名与失败原因，可在访达 / 文件管理器中显示或用默认
  应用打开；二进制保留十六进制预览。

### Changed

- **Commit 面板简化**：默认只留标题行、提交信息框、状态行
  与 Commit/Push，类型前缀、AI 生成 / 审查、Amend 与
  全部提交收进更多菜单。
- **删除文件灰色删除线**：Changes、分支对比、提交历史与
  文件树中的删除文件灰色加删除线显示，路径同步变淡。
- **MD3 视觉对齐**：token、tonal 按钮、开关、chip、菜单项、
  进度、搜索栏、列表行、Settings 分段控件与文件树 VCS
  角标统一 MD3 形态，深 / 浅两套。
- **release 产物路径清理**：启用 `trim-paths`，发布二进制
  不再嵌入构建机绝对路径；源码构建工具链下限随之抬到
  Rust 1.101，仓库 `rust-toolchain.toml` 已钉 1.101.0。

### Fixed

- **终端 Tab 补全**：Tab / Shift+Tab 不再被焦点遍历吞掉，
  直通 PTY，shell 补全与反向选择（CSI Z）恢复；终端搜索
  打开时 Tab / Shift+Tab 跳下 / 上一个匹配。
- **稳定性防御**：光标 / 选区陈旧状态钳制，panic 日志
  落盘，异常状态不再直接带崩窗口。
- **外部 ref 变化监听**：监听 reftable 目录，外部改动
  分支后界面及时刷新；状态栏分支胶囊可截断不再撑爆。

## [0.6.0] - 2026-12-22

### Added

- **Pull 冲突弹窗**：Pull 停在冲突态时弹出冲突文件列表，
  点「解决…」直接进三方合并，不再只给一条失败提示。
- **AAR 归档预览**：`.aar` 按 ZIP 结构打开为归档 Tab，摘要显示
  清单包名、`classes.jar` 大小、资源文件数与 `jni/` Native 库，
  默认预览文本 `AndroidManifest.xml`。
- **大文件只读分块视图**：超过 32 MiB 的文本文件秒开为只读
  分块视图，不再整文件载入卡死；支持键盘翻页、点击选行、
  复制当前行与会话恢复定位，300 MB 文本打开内存增量约 6 MB。
- **全局查找历史**：关闭查找框即记录，保留最近 20 条，
  查询框旁下拉可复用与清空，Alt+↓ 切换。
- **Tab 拖拽排序**：拖动 Tab 调整顺序，插入线指示落点，
  顺序与当前 Tab 立即写入会话持久化。
- **分支最近切换排序**：本地 / 远程分组内按最近切换优先、
  其次最近更新排序，切换历史按仓库持久化。

### Changed

- **左栏图标集**：导航图标换为可区分的 MD3 粗线条集，
  Changes 与 Stash 不再与分支 / 历史图标撞脸。
- **毛玻璃加强**：窗口背景透光度提升，深 / 浅两版侧栏与
  顶 / 底栏的系统模糊更明显，编辑区仍保持不透明。
- **Git Log 泳道收窄**：分支泳道间距与节点缩小、图列封顶，
  超出部分以 +N 标注，提交信息列不再被泳道挤占。
- **gpui-kit 升级至 1.1.0**，官方 gpui 仍为 0.3.0；
  基准与打包只保留 gpui-pre 后端。

### Fixed

- **打开失败提示**：文件不存在、无权限或非普通文件时发 Toast
  说明原因，不再点击无反应；会话恢复预热不打扰。

## [0.5.0] - 2026-12-21

### Added

- **Material Design 3 界面**：深 / 浅双版按 MD3 token 与组件
  重构，导航胶囊、卡片、按钮、开关与 Settings 统一形态。
- **毛玻璃窗口背景**：默认开启，Settings → Appearance 可关；
  侧栏与顶 / 底栏透出系统模糊，编辑区保持不透明。
- **Select Opened File**：文件树瞄准按钮、⌥F1 后按 1、命令
  面板与编辑菜单均可定位当前文件，展开祖先目录并高亮。
- **Changes 单链目录合并**：只有一个子目录且无直接文件的
  目录链合并为一行相对路径，少展开层级。
- **AI Review 补完**：点击发现跳转 Diff 对应行；分支对比
  范围接通只读三点 Diff；取消经可取消流式请求真正中止
  在途请求，Esc / 点击遮罩同样取消。

### Changed

- **README 双语重写**：中英双语、定位与亮点优先，主界面
  截图更新为 MD3 深 / 浅两版。

### Fixed

- **隐藏系统垃圾文件**：`.DS_Store`、`Thumbs.db` 等 OS
  生成文件不再出现在文件树、Quick Open、全局搜索与
  Changes 未跟踪列表；已跟踪的同名文件仍正常显示。

## [0.4.0] - 2026-12-20

### Added

- **Diff 横向滚动**：Unified 与 Side-by-Side 视图支持横向滚动
  查看长行，行号 / 复选框 / 前缀列固定，Side-by-Side 两侧
  同步横滚，分隔比例可拖拽。
- **分支对比**：只读三点（merge-base）分支对比，
  返回 ahead / behind 计数与文件状态分类；顶栏入口打开只读对比弹窗，点击文件只读查看 Diff。
- **AI Review**：Diff 降噪过滤（跳过二进制、lockfile 与
  生成产物）、确定性体积上限、结构化 Prompt 与容错解析；
  Changes 面板 Review 按钮优先审查已暂存变更、无暂存时回退未暂存，异步可取消，结构化发现弹窗点击跳转 Diff，不阻断 Commit。
- **同步计数样式可配置**：Settings → Git 新增同步计数样式
  （箭头 ↑↓ / 数字 / 不显示），顶栏分支胶囊与 Pull / Push
  按钮计数共用，变更即时生效。
- **README 深浅截图**：README 主界面截图按深 / 浅模式自适应。

### Changed

- **Toast 重设计**：语义图标徽标卡片、统一圆角与间距 token、
  合并计数胶囊、排队提示胶囊，入场改为淡入上浮。
- **深浅双版 UI 精修**：Dark / Light 表面层级与 palette
  token、NavRail 激活指示与顶栏胶囊、Changes 分区头与状态
  徽章；按钮 / 复选框 / 导航项补齐悬停、按下与禁用态；
  模态遮罩、字号缩放、长路径与长名省略截断全局统一。
- **顶栏 pill 文字居中**：锁定显式行高，中文回退字体下
  项目 / 分支 / 搜索框文字上下居中。
- **终端面板头图标化**：搜索 / 复制 / 重启改为图标按钮
  并带 Tooltip。

### Fixed

- **保存原子写**：用户文件保存经同目录临时文件原子替换，
  保留权限，符号链接回退原地写；文件元数据加载遇 poisoned
  Mutex 不再 panic。
- **滚动锁轴**：双轴滚动视口按手势轴锁定，竖滚不再带动
  横向偏移。
- **Changes 行高锁定**：文件多时树 / 列表行不再被纵向
  flex 压扁裁切；长文件名省略截断不折行重叠。
- **macOS 细节批次**：无窗口时应用级菜单动作、窗口几何
  持久化、终端 Edit 菜单与 Cmd+←/→、Bring All to Front
  保持激活窗口、Bundle 本地化声明；可选 Developer ID
  签名 / 公证打包路径（默认 ad-hoc 不变）。


### Added

- **分支菜单补齐 Android Studio 操作集**：分支弹窗每行保留
  「切换」与「操作 ›」，展开操作面板提供 Checkout and Rebase
  （切换并把目标分支变基到当前分支）、Checkout and Merge
  （切换并把当前分支合并进目标）、Merge into Current、
  Rebase Current onto This、New Branch from This、Rename 与
  Delete；当前分支可从此新建与重命名，远程分支可从此新建。
  组合操作与变基 / 删除一样先二次确认并点名两个分支，
  detached HEAD 时明确拒绝；新建自 / 重命名在弹窗内输入
  新名字回车确认，Esc 只取消该操作不关弹窗。

### Changed

- **Blame 改为左侧标注栏（Android Studio Annotate 形态）**：
  光标行行尾的作者 / 相对时间 / 提交摘要浮层在滚动时与文本
  错位，移除浮层，标注移到编辑器左侧固定列：组首行显示
  「作者 · 相对时间」，同提交后续行留空、按提交年龄着色连块，
  光标行高亮，悬停 Tooltip 看提交摘要与短 oid，点击跳提交
  详情，右键标注栏可关闭，栏上滚轮转发编辑器且与编辑器
  滚动同步。设置 → Git 的行内开关去掉（旧 `settings.json`
  的 `inline_blame` 字段解析时忽略），标注栏经菜单 /
  命令面板「Blame 标注」或 `Cmd/Ctrl+Shift+B` 切换，打开
  文件时不再预拉 blame 数据。标注栏宽度按最长标签
  自适应收紧，不再固定宽留空白。

- **文档独立化清理**：README、NOTICE、工具链注释与
  BENCHMARKS 口径说明去除旧项目来源表述，文档自包含；
  历史审计文档标注为历史记录，RFC-001 原文保留。

- **macOS 窗口与菜单细节**：窗口最小尺寸
  880×560，红绿灯纵向居中修正；关闭最后一个窗口后
  点击 Dock 图标可重开空工作台。File 菜单新增
  Close Window（`Cmd+Shift+W`），Window 菜单新增
  Bring All to Front；文件树头部按钮补 Tooltip；
  macOS 打包脚本改用 `plutil` 写入版本号。

### Added

- **Commit 面板右键回滚**：Changes 树 / 列表视图的文件与
  目录行右键菜单（Android Studio Commit 工具窗形态）新增
  `Rollback…` 危险项，行内同步提供回滚按钮与 Tooltip；
  确认框居中模态列出文件、作用侧与不可撤销说明，Cancel
  默认聚焦。已暂存回滚恢复到 HEAD（连未暂存一起丢弃，
  含重命名原路径与尚无 HEAD 的初始仓库），未暂存只丢
  工作区保留暂存，未跟踪（含 intent-to-add）删除文件，
  目录批量展开执行；冲突文件禁用并引导合并解决器。
  回滚后刷新 Git 状态与 Diff，已打开文件重载、已删文件
  关 Tab 并清草稿，未暂存已跟踪文件保留撤销回滚补丁。

- **终端搜索 / 链接 / 复制**：`Cmd/Ctrl+F`（终端焦点内）
  打开终端内搜索栏，跨 scrollback
  大小写不敏感匹配、高亮全部命中并计数，
  `Enter` / `Shift+Enter` 跳转并滚动定位，
  `Esc` 关闭；面板头新增搜索入口按钮。输出中的
  `http(s)://` 与 `www.` URL 自动下划线识别，
  `Cmd` / `Ctrl` + 点击在浏览器打开。复制改进：
  双击选词、三击选行、全选（`Cmd+A` /
  `Ctrl+Shift+A`）、有选区时面板头出现复制按钮、
  右键有选区复制无选区粘贴、复制文本逐行去尾空格。

## [0.3.0] - 2026-12-17

Linux `.tar.xz` 实测 11.86 MiB（≤ 15 MiB 门禁），
全仓测试 905 项通过；macOS 实机验收（观感、IME、
终端中文输入）已通过。

### Known limitations

- macOS `.dmg` 为 ad-hoc 签名、未公证。下载后首次打开可能被
  Gatekeeper 拦截。将 `FlintEdit.app` 移入「应用程序」后执行
  `xattr -dr com.apple.quarantine /Applications/FlintEdit.app`
  再打开。
- 内置终端为单会话版：多页签、鼠标上报与链接识别后续里程碑。
- 界面语言切换覆盖主要界面，次要长尾文案仍可能为中文。

### Added

- **Commit 面板重新设计**：文件行左侧勾选框即提交范围
  （勾选 = 已暂存，点击切换），选中行高亮且 Diff 跟随
  选中文件；提交信息输入框加大，类型 chips 紧凑单行，
  AI 生成与历史保留在信息区；Amend 与全部（-a）改为
  勾选框并与 Commit / Commit & Push 同处底行；新增
  提交前检查行，汇总将提交文件数、未勾选剩余与阻断项。


- **事件通知浮层**：操作成功 / 警告 / 失败等事件通知改为右下角
  浮层卡片（状态栏上方、宽 380px、语义色左边条与圆点、标题与
  说明分行），最多同时显示 3 张、超出排队补位，同文案合并计数；
  Info / Success 5 秒、Warning 8 秒自动消失，Error 保留至手动
  关闭，悬停暂停计时。状态栏只保留分支、编码、光标位置与忙碌
  等常驻状态，不再复述事件通知。

- **全局搜索模态框**：`Cmd/Ctrl+Shift+F` 改为居中大模态框，
  不再整屏盖住编辑器。查询行内嵌大小写 / 全词 / 正则开关，
  范围、文件掩码与排除 glob 各一行；左侧结果按文件分组
  （文件头与计数、行号独立列、匹配高亮、超长行围绕匹配
  截断），右侧上下文预览随选中行刷新，鼠标悬停同步选中，
  `PageUp/PageDown` 整页移动。选中词预填、查询历史本地
  保存上限 20 条、输入防抖约 120ms、结果虚拟列表，计数与
  截断口径明示。`Enter` 打开文件并把结果钉到底部 Find
  工具窗，`F3` / `Shift+F3` 逐条遍历；`Esc` 关闭回编辑器。
  内核补全词边界、包含 / 排除 glob 与正则匹配（正则引擎
  已在既有依赖树中，直接依赖增量近零）。

- **全局替换与文件内查找/替换入口**：全局搜索模态框新增
  替换页签，逐条勾选（默认全选、可全选/全不选）、右侧
  预览替换后行文本，正则模式支持 `$1` 捕获组展开；写回
  走仓库写队列排他区，逐条校验原文与搜索时一致，不符
  跳过，有未保存修改的文件整文件跳过，结果以通知汇总
  说明。文件内查找补 `Cmd/Ctrl+F`、替换补
  `Cmd/Ctrl+Alt+F`（避开隐藏应用与全局搜索键位），Edit
  菜单与命令面板同步登记。顶部命令框占位文案与实际能力
  对齐为「搜索文件...」（快速打开只搜文件名）。

- **内置终端**：`Ctrl+\`` 打开/关闭底部抽屉终端（命令面板与
  View 菜单同步登记），首次打开才在仓库根目录以登录 shell
  启动（`$SHELL`，缺失回退 zsh/bash），关闭抽屉会话继续
  运行。支持输入输出、窗口 resize 同步 PTY、10000 行
  scrollback（滚轮与 `Shift+PageUp/PageDown`）、拖拽选区与
  复制/粘贴（含 bracketed paste）、OSC 标题、进程退出保留
  输出并可回车重启；ANSI 16 色与前景/背景/光标色随深浅
  主题。单会话版：多页签、鼠标上报、链接识别与 IME 组合
  输入后续里程碑。macOS 实机待验收。

- **多光标**：`Alt+Click` 添加光标、`Alt+Shift+拖拽` 列选区、
  `Esc` 收起为单光标，多光标输入、删除与粘贴由编辑器组件层
  处理；应用层新增 `Cmd/Ctrl+D` 选中当前词并逐个添加下一个
  相同词选区（回绕查找、跳过已选位置、上限 100 个选区），
  命令面板与 Edit 菜单同步登记，状态栏在多光标时显示选区
  数量。macOS 实机与中文 IME 组合输入待验收。

- **命令面板**：`Cmd/Ctrl+Shift+P` 打开顶部居中浮层，模糊检索
  64 条现有动作（文件、编辑、视图、外观、Git、窗口与应用），
  支持英文关键词与中文拼音首字母、方向键与回车、鼠标点击，
  最近使用的命令在空查询时置顶；无仓库时 Git 类命令置灰并
  说明原因。执行与菜单、快捷键共用同一动作分发；主题与界面
  语言可直接在面板中切换并持久化。推送弹窗的快捷键保留
  `Cmd/Ctrl+Shift+K`，`Cmd/Ctrl+Shift+P` 改为命令面板。

### Fixed

- **左侧栏开关位置歧义**：开关从顶栏右上角移到最左
  （紧邻它控制的左栏），Tooltip 改为「切换左侧栏」，
  并以激活态反映左栏当前展开状态。


- **代码评审修复批次**：命令面板回车双发（两条回车路径
  一次性取走结果、带修饰键回车不执行、点击同理关闭）；
  终端退出前排空尾部输出、渲染锁内只拷贝单元格、触控板
  精确滚动累计余量；未跟踪 Diff 仓库边界校验与未跟踪判定
  收紧到 exit 1；空树 OID 只缓存成功；推送预览与未提交
  Diff 仅空仓库无 HEAD 时回退、其他错误上抛；旧版 Git
  Stash 预览回退；空暂存列表不再卡住处理中计数；Diff
  草稿上限 32 份；C-style 引号文件名（tab/引号/换行）
  正确解引号；语言切换补通知终端面板。


- **打开未暂存 Diff 崩溃**：Hunk 头与 Stash 危险按钮在
  按钮组件已设置悬停样式后又叠加一层悬停样式，渲染时
  直接 panic。移除重复叠加，保留危险色文字。


- **切换仓库后旧异步结果串仓**：历史、文件历史、标签、
  远端、分支、Stash 列表与预览、提交信息、推送预览
  （及合并文件、Blame）等只读加载此前无仓库世代守卫，
  切仓后旧仓库的迟到结果会写进新仓库界面。统一收口
  到带世代守卫的加载投递，旧结果一律丢弃；文件树
  后台扫描同步加世代守卫，异根扫描取代旧扫描。

- **Quick Open 在 UI 线程同步扫仓**：文件树后台扫描未
  完成时按 `Cmd/Ctrl+P` 此前会在 UI 线程同步遍历全仓
  （且与后台扫描重复一遍），大仓库明显卡顿。改为先
  显示「正在索引文件…」，复用文件树后台扫描结果，
  完成后自动换入候选；符号索引构建的同类同步扫描
  一并改为后台扫描后重试。

- **AI 设置保存/拉取按钮卡死**：保存与拉取模型此前
  共享世代号，先点保存再点拉取会让保存回调被判陈旧
  提前返回，按钮永久停在 Saving… 且档案未保存。
  改为两操作独立世代号、完成时先清忙碌标志再判定
  应用、且两按钮互斥（任一进行中另一不可启动）。

- **设置文件解析失败静默重置**：`settings.json` 单个坏
  字段（如手改写错主题字面量）此前使整份设置回默认，
  并被下一次保存永久化。改为逐字段容错（坏字段只丢
  该字段、其余保留）；丢弃过内容时先把原文备份为
  `settings.json.bak-<时间戳>` 并弹通知说明，不再
  静默丢失。

- **仅大小写改名覆盖同名文件**：大小写敏感文件系统上
  `A.txt` 与 `a.txt` 并存时，把前者改名为后者此前会
  绕过存在性检查并原子覆盖目标。改为比较源与目标的
  inode：目标存在且非源文件本身一律拒绝；大小写不
  敏感文件系统上同文件改大小写仍正常放行。

- **Markdown 链接路径逃逸**：预览中相对 `../` 多级逃逸、
  绝对路径与 `file://` 指向工作区外的链接不再打开任意
  磁盘文件，改为提示目标在工作区外；词法归一化越界
  直接拒绝，符号链接指向界外同样拦截。本地图片解析
  同步加工作区边界，界外图片不加载。工作区内相对与
  绝对链接、纯锚点跳转不受影响。

- **macOS 菜单一致性**：窗口菜单标题保持字面量 `Window`
  以便系统注册窗口菜单（窗口列表自动填充），新建窗口与
  关于不再跨菜单重复登记，视图菜单补齐 Stash 面板入口；
  Commit / Pull 的菜单等价键与命令面板标注对齐
  （`Cmd/Ctrl+K` / `Cmd/Ctrl+T`，别名键位照常生效），
  并有单测锁定菜单、命令面板与键位表三处一致。
  macOS 实机呈现待验收。

- **未跟踪文件 diff 预览不再写 index**：预览改走只读
  `git diff --no-index`，不再以 intent-to-add 污染暂存区；
  此前预览后 `git stash push -u` 会全仓失败、丢弃可能清空
  未跟踪文件内容、Commit 按钮误亮。intent-to-add 仅在真正
  按行暂存时创建，丢弃与 stash 前统一清理。
- **路径按字面量传给 Git**：所有路径参数使用 literal
  pathspec，文件名中的 glob 字符（如 `a*.txt`）不再波及
  同目录其他文件。
- **空仓库未提交 diff**：空树对象按仓库对象格式解析，
  SHA-256 仓库不再因硬编码 SHA-1 空树报错。
- **行级暂存无末尾换行**：旧文件无末尾换行时只暂存新增行
  不再把两行拼成一行；无换行边界强制配对选中。
- **diff 路径尾随制表符**：带空格文件名不再把制表符并入
  路径。
- **合并解决写回保留行尾**：CRLF 与末尾换行状态按原文件
  保留，不再统一改 LF 并补末尾换行。
- **合并提交 diff**：Git Log 显示合并提交相对第一父提交的
  变更，不再显示无变更。
- **Stash 预览含未跟踪文件**：`stash show` 带
  `--include-untracked`，与保存时的默认行为一致。
- **Push 同步状态**：`rev-list` 失败时上抛错误，不再伪装
  为已同步。
- **脏 Tab 与 diff 草稿**：关闭 Tab 前同步落盘草稿；
  diff 路径切换时保留未保存的右侧草稿，切回自动恢复。
- **状态栏错误与忙碌指示**：状态刷新错误与进行中的写操作
  在状态栏可见，不再静默。

## [0.2.0] - 2026-12-15

### Known limitations

- macOS `.dmg` 为 ad-hoc 签名、未公证。下载后首次打开可能被
  Gatekeeper 拦截并提示应用已损坏（ad-hoc 签名无法通过
  公证校验）。将 `FlintEdit.app` 移入「应用程序」后执行
  `xattr -dr com.apple.quarantine /Applications/FlintEdit.app`
  再打开。
- macOS 沉浸头部、菜单、动效与整体观感待人工实机验收。
- 界面语言切换覆盖主要界面，次要长尾文案（部分错误消息与
  日志）仍可能为中文。
- 无命令面板、内置终端与多光标，排期见 `docs/ROADMAP.md`。

### Fixed

- **左侧栏宽度钳制恢复**：左栏拖拽宽度重新钳制在
  180–480px，小窗口上限收紧到窗宽一半，拖拽中实时生效，
  拖拽结束与窗口缩放后布局事件再兜底。

- **Git Log 详情栏排版**：详情栏默认占比放宽、拖拽下限提高，
  「变更文件」标题不再被增删徽标与比例条挤成竖排（比例条改
  标题行下方整宽），徽标不收缩，文件行增删数列收紧给文件名
  让宽。

- **顶部栏项目下拉菜单恢复**：点击项目名重新展开项目菜单
  （Open… / New Window / 最近项目 / Open in New Window），
  不再直接打开系统目录选择器；Esc 与点击外部关闭，
  提交历史弹出层同样恢复统一关闭。

### Changed

- **界面细节打磨**：文件树选中底整行铺满（左右内缩 4px、去掉
  左缘蓝条），长文件名省略号截断；面包屑栏改 `editor_bg` +
  发丝线融入编辑区，状态栏左侧不再重复完整路径、只留就绪
  状态；NavRail 重塑为 52px 纯图标轨（激活蓝胶囊白图标、
  非激活银白图标、计数徽标，名称与快捷键进 Tooltip），
  全局搜索移入 NavRail 底部，顶栏右侧改为侧栏
  开关；激活 Tab 顶部强调线内缩圆头、不在圆角处探出；
  行内 Blame 分隔符统一为中点。

- **AI API key 只存本地**：key 只存入本地文件，Settings
  不再提供存储后端选择，界面文案不再提及文件权限细节。
  旧版存钥匙串的 key 首次读取时迁移到本地并删除旧副本，
  此后不再访问钥匙串；旧设置文件中的存储偏好字段解析时
  忽略。

- **设计规范落实**：浅色 NavRail 改高对比深炭灰锚点轨（深色为
  最暗基准层，轨前景走 `rail_fg` / `rail_fg_muted` token）；
  深色表面带微冷调近黑、选中态低饱和冷蓝灰；圆角阶梯统一为
  5/7/10/14px，计数角标与胶囊全圆；顶栏居中全局命令框
  （`surface_input` 底、占位含快捷键提示，点击唤起命令面板）；
  编辑区底部新增 26px 面包屑栏，状态栏右侧收口 Git 分支；
  Git Log 引用徽标改浅底描边微胶囊、拓扑节点圆点加选中外环、
  详情栏复制 Hash 与 Diff 比例条、面板头刷新；Diff 统一/并排
  改分段控件。`docs/DESIGN.md` 同步完整规范。

### Added

- **可 Pull / Push 数量显示**：顶栏与 Changes 面板的 Pull /
  Push 按钮在有待拉取 / 待推送提交时带计数（`Pull ↓N` /
  `Push ↑N`），为 0 不显示。分支未配置 upstream 时按同名
  远程跟踪分支（优先 `origin`）只读比对 ahead/behind，
  分支胶囊同样显示 `↑a ↓b`；不写 git 配置、不伪装跟踪关系。

- **AI 配置与 AI Commit**：Settings 新增 AI 区，多模型档案
  （OpenAI 兼容 / Anthropic / Gemini 三类线协议、预设、
  拉取模型、默认档案与生成时临时切换）；Commit 面板可基于
  staged diff 流式生成提交信息（Conventional Commits 格式与
  语言选项、自定义补充指令、取消保留已生成部分、可撤销回
  生成前内容），失败时保留原输入并给出可读提示，不自动
  commit / push。API key 只存本地文件，界面只显示掩码。
- **JSON5 语法高亮**：`.json5` 按 JavaScript grammar 上色
  （注释、单引号字符串、无引号键与尾随逗号均可解析），
  文件树徽标与 `.json` / `.jsonc` 一致。
- **顶部栏项目下拉菜单**：点击项目名展开菜单——Open… /
  New Window（带快捷键标注）、最近项目列表（当前项目打勾，
  父目录短标签区分同名项目）、Open in New Window 列表；
  点选、Esc 或点击外部关闭，中英双语文案。

- **Markdown 预览文本选中复制**：预览文本可拖拽选中（跨段落 /
  列表 / 表格 / 代码行），双击选词、三击选整段、Shift+点击
  扩展选区；Cmd/Ctrl+C 复制、Cmd/Ctrl+A 全选、Esc 清除。
  复制内容为渲染后的纯文本，段间以换行分隔；拖拽选中后
  松开不触发链接跳转。
- **语法高亮语言扩充**：Kotlin 专用 grammar 默认启用（此前为
  可选构建 feature）；新增 Proto、CMake、Make、Lua、GraphQL、
  Astro、Svelte、EJS、ERB、Zig、Diff/Patch 专用高亮与
  JSDoc、Markdown 内联注入；`Makefile` / `CMakeLists.txt` /
  `Dockerfile` 按文件名判定。无专用 grammar 的语言近似降级：
  Dart/C#/Scala 按 Java、Ruby 按 Python、PHP/Vue 按 HTML、
  ArkTS（`.arkts`）按 TypeScript、INI/Conf/Properties 按
  TOML。SQL、Elixir 的 grammar 表过大，不默认启用，保持
  纯文本。Linux 整包实测 11.32 MiB ≤ 15 MiB 门禁。

- **可拖拽分隔条**：Markdown 分屏、Git Log 三栏（提交列表 /
  变更文件 / Diff 预览）与并排 Diff（含二进制对比）的分隔线
  均可拖拽调整占比，悬停与拖拽中以强调色显形，各栏有最小
  占比下限；比例为视图状态，重启恢复默认。
- **Tab 中键关闭与右键菜单**：文件 Tab 与 Diff 芯片中键直接
  关闭；右键菜单提供关闭 / 关闭其他 / 关闭右侧标签页 /
  关闭全部（Diff 芯片为关闭），中英双语文案。
- **Cmd/Ctrl+hover 定义下划线**：按住主修饰键悬停在有定义的
  符号上时显示下划线与手型光标，点击跳转定义（多结果仍开
  候选面板）；无定义的符号不显示下划线。数据来自本地符号
  索引，索引未构建时 hover 触发惰性构建。
- **归档预览**：`.jar` / `.apk` / `.zip` 打开为归档 Tab
  （摘要卡 + 条目列表 + 文本条目有界预览 64 KiB）。ZIP
  中央目录手写解析（含 ZIP64 基本支持、条目数上限、
  路径穿越条目拒绝预览、畸形输入报错不崩溃），条目仅
  stored/deflate 有界解压。JAR 展示 `MANIFEST.MF` 主属性、
  类与签名文件计数；APK 解析二进制 `AndroidManifest.xml`
  （包名、版本、min/target SDK、权限、组件计数）、
  `classes*.dex` 类列表与 `lib/**/*.so` 列表。会话恢复、
  重命名迁移、关闭清理与编码转换守卫与图片/二进制 Tab
  同等处理；中英双语文案。
- **提交历史弹出层**：Commit 面板 History 改为锚定在
  Commit Message 标题行上方展开的弹出卡片（Recent
  messages 标题 + 可滚动的最近提交信息列表），不再内联
  挤压面板布局；点击填入输入框并恢复焦点，Esc 或再次
  点击 History 关闭。

- **编辑器行内 Blame**：光标行行尾以灰字显示作者、相对时间与
  提交摘要（未提交行显示未提交标记），点击注释跳转 Git Log
  提交详情；默认开启，可在设置 → Git → 行内 Blame 关闭，
  持久化到 `settings.json` 的 `inline_blame` 字段。原行侧
  Blame 栏保留，菜单文案改为「Blame 栏」以区分。SHA-256
  对象格式仓库（64 位 oid）的 blame 解析一并修复，此前该类
  仓库无任何 blame 数据。
- **系统打开**：macOS 可拖目录到 Dock 图标按项目打开、拖文件按单文件打开，Finder「打开方式」同路；Linux 桌面文件改为 `%F` 多路径。
- **界面语言切换**：设置新增语言选项，English（默认）/
  简体中文即时切换并持久化到 `settings.json` 的 `language`
  字段（`en` / `zh-CN`，旧设置文件缺失时默认 English）；
  覆盖原生菜单（切换时重建）、NavRail、面板标题、主要弹窗
  （设置 / Quick Open / 分支 / 标签 / Push / 文件操作 /
  确认对话框）、状态栏与空状态。次要长尾文案（部分错误
  消息与日志）仍可能为中文。

### Changed

- **GPUI 后端迁移**：组件库升级至 gpui-kit 1.0（`~1.0`
  钉版，只吃 patch），默认后端由分叉快照切换为官方
  `gpui =0.3.0` 与 `gpui_platform` 平台层；业务源码
  无 API 改动。
- **欢迎页 Logo**：改用正式应用图标（嵌入仓库内 128px
  图标文件，与打包图标同一形象），不再以强调色方块加
  字母近似绘制。
- **全局视觉规范收敛**：深色改为近黑中性灰阶、浅色同步为中性
  纸面灰阶，选中态改中性灰底，边框更淡，圆角阶梯放宽
  （5/7/10/14px），语法色改低饱和档；深浅两套正文、次要文字
  与语法色均过 WCAG AA，规范见 `docs/DESIGN.md`。

- **Git Log 界面统一**：分支过滤由一排 chip 改为下拉选择
  （菜单列全部引用与全部分支，超量分支不再选不到，点外 /
  Esc 关闭）；搜索框定宽。提交行标题单行省略、引用徽标
  超量折叠 `+n`，作者与短 OID 定宽列对齐，
  选中底内缩圆角与文件树同规格。详情栏统一面板表面，
  提交标题半粗、正文次级色，变更文件增删数右对齐并用
  VCS 语义色。提交列表加列头（提交 / 作者 / 日期 / Hash），
  标题起始位置逐行对齐、引用徽标紧随标题，新增相对日期
  定宽列；详情栏元信息分档（作者 / 日期 / 引用徽标），
  变更文件区带文件数与增删汇总，文件行带 A/M/D 状态字母，
  二进制文件显示「二进制」而非 +0 -0。三栏默认占比改为
  提交列表 38% / 变更文件 19% / Diff 43%，Diff 拖拽下限
  提高到 24%，并排 Diff 两侧不再被挤到只剩行首；提交行
  作者 / 日期 / Hash 定宽列收紧、引用徽标只展示第一个
  （其余折叠 `+n`，完整引用见详情栏），长徽标截断封顶，
  Diff 展开时隐藏相对日期列，标题可读宽度增加；
  详情栏目录分组头只保留尾部两段路径，文件行增删数改
  定宽右对齐。
- **Commit 面板简化**：默认只保留提交信息输入框、Commit /
  Commit & Push、历史与 AI 生成；Conventional Commits 类型
  前缀、Amend、全部改动 (-a)、AI 档案切换与 AI 禁用提示
  收进标题行 ⋯ 菜单（Amend / -a 生效时按钮高亮，菜单内
  以勾选标记状态；Esc / 点击外部关闭）。
- **macOS 打包改用 diskutil**：`scripts/package_macos.sh` 默认以
  `diskutil image create/attach` 与 `diskutil eject` 打包并校验
  `.dmg`（staging 含 `FlintEdit.app` 与 Applications 链接，
  挂载后断言可执行文件存在），避免 hdiutil 弃用警告；
  `--use-hdiutil` 保留旧路径回退。`.dmg` 体积门禁为 15 MiB。

- **包体积门禁**：双平台（macOS `.dmg`、Linux `.tar.xz`）
  由 ≤ 11 MiB 调整为 ≤ 15 MiB，打包与基准脚本的判定值、
  文案及现行文档口径同步更新；历史实测记录不改写。
- **设置模态固定高度**：卡片固定 720×600px（窗口更矮时按
  窗口高度封顶），切换分类不再改变高度；右栏内容统一在
  滚动容器内滚动，切页回到顶部。

- **全局设计规范收口**：新增分组卡片表面 `surface_card`
  （深色比浮层略亮一档、浅色浅灰，正文与次要文字在其上过
  WCAG AA 并纳入测试）与间距阶梯 `SPACE_5` / `SPACE_6`；
  新增 `group_card` / `card_section_title` / `nav_item`
  原语。设置改为左分类导航 + 右卡片分组（720px，外观：
  主题与字号；Git：Pull 策略），即改即存与关闭 / 焦点行为
  不变。列表型弹窗卡片内边距统一为 16px、间距 12px
  （`dialog_shell` 一处定义），空状态图标圈与留白按新阶梯
  放大。规范见 `docs/DESIGN.md`。

### Fixed

- **macOS `.dmg` 打开报「已损坏」**：打包脚本组装 `.app` 后
  增加 ad-hoc 签名（`codesign --force --deep --sign -`）封口
  bundle 并校验，挂载校验时复验签名；本地打包与 Release
  工作流共用同一脚本。ad-hoc 签名、未公证的产物带隔离标记
  时 Gatekeeper 按「无法验证开发者」拦截，可右键「打开」
  放行，不再误报损坏。

- **Markdown 预览选区接线缺失**：TabHost 补回预览选区状态
  与重绘通知回调，`render_preview` 调用与选区签名一致，
  修复编译错误，选中复制恢复可用。

- **变更列表长文件名换行错乱**：变更、文件树与 Stash 列表行
  标签改为单行截断省略（`min_w_0` + 不换行 + 省略号），
  长文件名不再折行与相邻行重叠。

- **关闭 Tab 后快捷键失效**：关闭 / 切换 Tab 落到 Markdown
  Preview、图片、Diff 等无编辑器内容时，焦点恢复到 TabHost
  本体（可编辑内容回编辑器），全局快捷键不再因焦点元素
  卸载而失效；另加 focus-lost 兜底覆盖切面板、浮层恢复等
  其余卸载路径。
- **AI 生成提示重复**：无暂存变更时禁用理由不再同时写入
  状态行，渲染层对与禁用理由同文案的状态行去重，只显示一行。
- **提交阻止原因重复**：同一原因此前同时出现在面板常驻提示、
  红色错误行与状态栏 Toast 三处。现统一以面板常驻提示为
  唯一展示位：移除错误行，`Cmd/Ctrl+K` 与下游提交守卫被拦
  时只展开面板并聚焦输入框、不再发 Toast；冲突文案与提交
  守卫同源，AI 状态行对两类常驻提示统一去重。

## [0.1.0] - 2026-12-14

首个公开版本：轻量文本 / 代码编辑器与内置 Git 工作台，
提供 macOS arm64 `.dmg` 与 Linux x86_64 `.tar.xz`。

### Known limitations

- 内存门禁（10 Tab 稳态 ≤ 50 MB）在 macOS 上口径待重新
  定标：`phys_footprint` 实测高于该门禁，优化与复测进行中。
- macOS `.dmg` 未签名、未公证。首次打开如被系统拦截，
  将 `FlintEdit.app` 移入「应用程序」后执行
  `xattr -dr com.apple.quarantine /Applications/FlintEdit.app`
  再打开。
- macOS 沉浸头部、菜单、动效与整体观感待人工实机验收。

### Changed

- **配色对齐**：深色表面中性化、选中行钢蓝、次级文字提亮、
  Git 拓扑泳道提饱和；语法高亮改为自有双轨高分离配色
  （关键字 / 字符串 / 数字 / 函数 / 类型色相分离），全部颜色
  过 WCAG AA 并有测试锁定。

### Added

- **动效**：弹层/模态/Quick Open 入场淡入上浮（160ms）、
  分支/标签/Quick Open 列表选中背景色渐变（120ms）、
  状态栏 Toast 滑入（180ms）、Tab 芯片淡入（140ms）；
  时长与缓动统一收敛到 `ui_kit::motion`，系统「减少动态
  效果」开启时直接渲染终态。

- **确认对话框统一打磨**：删除/新建/重命名、Discard、分支与
  标签删除确认、推送弹窗共用同一套按钮与卡片样式（28px 高
  半粗按钮、主/危险/次要/Ghost 四变体带悬停态、危险实底
  配白字过 WCAG AA）；确认框 440px 宽、20px 内边距，标题
  半粗、正文行高与层级统一，按钮取消在左、默认动作在右，
  回车确认、Esc 取消；列表型弹窗卡片统一浮层底色、描边与
  投影。深浅主题共用语义色。

- **macOS 菜单与窗口惯例**：App 菜单按 HIG 顺序（关于 / 设置 /
  服务 / 隐藏组 / 退出），新增窗口菜单（最小化、缩放、全屏、
  循环切换窗口）与帮助菜单；隐藏应用、隐藏其他应用快捷键
  与系统惯例一致，非 macOS 用 Ctrl 对应键。

### Changed

- **内存优化**：Tab 不再保存一份完整已保存文本（改存
  长度 + 双哈希指纹，脏标记在编辑变更时重算）；同时保留
  的编辑器实体上限 6 个，干净的非激活 Tab 退回惰性占位
  （光标/滚动保留，撤销栈随实体释放）；符号索引倒排表
  只存引用不再克隆整份定义点。构成与前后对比见
  `docs/BENCHMARKS.md` 第十四节，macOS 收益待真机复测。

- **编辑器画布底色**：深色画布此前是组件库默认近纯黑，
  与色板脱节；现随色板 `editor_bg`，当前行高亮、行号与
  gutter 同步覆写。
- **视觉层次与密度**：区域边框改半透明发丝线（靠表面色调
  分层，不再实线成格）；编辑器行号槽与编辑器同底色；浮层
  阴影改双层（环境层 + 接触层）；文件类型徽标改色调块
  （前景色低透明底 + 原色字，分深浅两档）；文件树与变更
  列表行高 20px → 26px、Git Log 行高 24px → 32px，文件树
  点击文件有选中高亮；macOS 等宽字体首选 SF Mono（缺失
  回落 Menlo）。

### Fixed

- **浮层关闭体验**：全部弹窗（分支 / 标签 / 推送 / 最近文件 /
  定义选择 / 设置 / 文件操作 / Quick Open）支持点击遮罩关闭，
  Esc 由根节点兜底关闭最上层（焦点不在卡片内也响应，确认态
  先取消确认），关闭后焦点恢复到打开前；编码菜单与 Diff
  范围下拉支持 Esc 与点击外部关闭；全局搜索焦点不在面板内
  时 Esc 回编辑器。遮罩阻断点击穿透到编辑器。

- **顶部栏空状态文案**：未打开项目时项目切换器显示
  「Open Project…」打开动作，不再显示应用名加下拉箭头，
  避免紧邻窗口控制按钮时被误读为应用菜单或窗口标题；有项目
  时仍显示项目名。

- **无参数启动空窗口**：无会话可恢复时打开空窗口，不再默认
  打开当前目录（图形界面启动时 cwd 可能是根目录）；命令行
  传目录/文件仍按路径打开。

- **macOS .dmg 内容结构**：镜像源目录改为包含 FlintEdit.app
  的 staging 目录（附 Applications 链接），不再把 .app 本身
  作为源目录导致镜像内只有 Contents；打包后挂载校验根目录
  含 FlintEdit.app。hdiutil 弃用 WARNING 保留说明，未验证的
  diskutil 路径移除。

- **列表文字对比度**：文件树与变更列表的文件名改用主文本色
  （目录 semibold 强调），不再用次要灰；新增中间层
  text_secondary 供非激活 Tab 与状态栏面包屑使用，深浅主题
  均过 WCAG AA。辅助信息（作者、时间、行号）保持次要灰。

- **Diff Tab 关闭**：Diff Tab 只在从变更列表 / Stash 预览显式
  打开时出现在 TabBar，不再常驻占位；带与文件 Tab 一致的
  关闭按钮（激活常显、悬停显形），`Cmd/Ctrl+W` 在 Diff 页
  关闭 Diff 本身而非其后的文件 Tab，关闭后回到文件 Tab 或
  空状态。中心特殊面板（合并解决器 / 全局搜索）下
  `Cmd/Ctrl+W` 先回编辑器。
- **TabBar 溢出**：Tab 多到超出窗口宽度时改为横向滚动，
  不再在窗口边缘硬截断。滚轮/触控板横向滚动，激活 Tab
  变化时自动滚入可见区，边缘 Chevron 箭头提示溢出方向
  并可点击按视口步进；Markdown 模式分段控件固定右侧。
- **编辑器快捷键**：全局键位表不再占用文本编辑键位。撤销回滚由
  `Cmd/Ctrl+Z` 改为 `Cmd/Ctrl+Alt+Z`，macOS 编辑菜单改用标准
  撤销/重做/剪切/复制/粘贴/全选/查找动作，菜单等价键与编辑器
  行为一致；提交新增 `Cmd/Ctrl+K` 别名（原 `Cmd/Ctrl+Enter`
  保留）。

### Changed

- **包体积优化**：应用图标 PNG 以 pngquant（quality 85–98）
  量化，`FlintEdit.icns` 由 909,291 B 降至 439,644 B，
  iconset 与 `assets/icons/` 同步量化；macOS `.dmg` 改用
  UDZO `zlib-level=9`，Linux `.tar.xz` 改用 xz `-9e` 并
  增加与 macOS 一致的 ≤ 11 MiB 门禁判定。Linux 实测
  `.tar.xz` 10,710,120 B（10.21 MiB）；macOS `.dmg` 估算
  由 11.02 MiB 降至约 10.6 MiB 以下，待真机打包确认。
  门禁数值不变，语法高亮覆盖不变。
- **macOS 沉浸式头部**：Overlay Titlebar，系统标题栏透明、
  红绿灯融入 40px 顶部栏（左侧预留、全屏收回），标题栏与
  工具栏合一；空白区拖拽移窗、双击走系统语义。顶部栏常驻，
  无仓库时保留应用名与搜索/设置入口。Linux 保持原生标题栏。
  macOS 真机红绿灯对齐与拖拽手感待验证。

- **macOS 打包**：`scripts/package_macos.sh` 打 `.dmg` 优先
  `diskutil image create from --format UDZO --volumeName`
  （`hdiutil create` 已弃用），旧系统不支持时回退 `hdiutil`；
  卷名、UDZO 格式与 11 MiB 门禁不变。

- **Markdown 默认模式**：打开 .md / .markdown 文件默认进入
  Preview 预览模式；Source / Split / Preview 分段控件与
  Cmd/Ctrl+Shift+V 循环切换不变，同一文件在会话内切换过的
  模式保持不变。

- **字号覆盖**：界面与编辑器字号改为全区域随设置缩放。代码区域
  （编辑器、Diff/合并代码行、Markdown 源码与预览）走编辑器字号，
  行号/Hunk 头/Blame/搜索代码片段走编辑器字号 -1；Tab、列表、
  按钮、面板头走界面字号，状态栏与辅助说明走界面字号 -2。
  此前 Diff/合并代码行与多处界面文字使用框架固定字号档位，
  改设置不生效。Diff/合并行高随编辑器字号缩放。
- **顶部栏与面板形态**：顶部栏左侧增加项目名入口（点击切换
  仓库），右侧增加搜索、设置与 Fetch/Pull/Push 动作；文件树
  增加文件夹图标与文件类型徽标；Git Log 面板头部改为标题 +
  提交计数，分支筛选靠右，未选中提交时右侧显示详情占位。

- **启动渐进式加载**：首帧先呈现最小壳（主题底色、TabBar 与
  面板骨架，布局尺寸与最终一致），仓库接入、会话 Tab 恢复与
  原生菜单安装在首帧后异步填充；快捷键绑定仍在开窗前同步
  注册。启动埋点新增 `app_constructed`、`keys_done`、
  `menus_done`、`window_open_requested`、`content_ready`，
  壳首帧（`first_render_done`）与内容就绪分开计量。
- **默认字号**：编辑器等宽字号与界面字号默认值均为 13px。
  字号为逻辑像素，全平台统一默认值；已保存的
  `settings.json` 值原样保留，不受默认值变更影响。

### Added

- **Diff 三视图**：单文件 Diff 同一 Tab 内下拉切换
  Uncommitted（工作区 vs HEAD，暂存与未暂存合并，只读核对）/
  Unstaged（工作区 vs Index）/ Staged（Index vs HEAD），
  头部显示 `+N -N` 增删统计；从变更列表打开时默认视图与
  来源一致，无对应变更时显示空状态说明。
- **语法高亮覆盖补齐**：新增 Go、C/C++、HTML、CSS 专用
  Tree-sitter grammar（gpui-kit 既有 feature），并开启
  `tree-sitter-tsx` 修复 `.tsx` 此前只映射扩展名、未编译
  grammar 而静默纯文本的问题。无专用 grammar 的语言降级
  映射上色：XML/SVG 按 HTML、SCSS/Less 按 CSS、
  Groovy/Gradle 与 Kotlin（默认构建）按 Java；Kotlin 专用
  grammar 仍为可选 feature `kotlin-highlight`。既有覆盖
  Rust、TypeScript、JavaScript、Python、Java、Swift、JSON、
  TOML、YAML、Shell、Markdown 不变，`.ets` 按 TypeScript、
  `.jsonc` 按 JavaScript。Linux 截图验证 Python、
  JavaScript、TypeScript、Go、XML、Gradle 上色。
- **统一设计规范**：新增 `docs/DESIGN.md`（表面层级、圆角阶梯
  4/6/8/12px、边框层级、统一状态语义、间距与字号层级、文件
  类型徽标、组件要点），`theme.rs` 新增对应设计 token 与文件
  徽标色板。TabBar 改为圆角卡片式：激活 Tab 为编辑器底色 +
  顶部 2px 强调线 + 顶部圆角、底部与编辑区连通，标题加粗；
  非激活 Tab 透明底、悬停高亮；文件 Tab 带扩展名徽标、Diff
  Tab 带 `±` 徽标；脏标记与关闭按钮同位，关闭按钮在激活或
  悬停时显形。全界面圆角、悬停/选中态与浮层卡片按规范统一，
  组件库主题（输入框、菜单、列表、焦点环、半径）同步映射。
  深浅双主题，WCAG AA 测试保持通过；macOS 真机视觉待验证。

- **macOS 打包**：新增 `packaging/macos/Info.plist`
  （Bundle ID `io.github.donglua.flintedit`、版本 0.1.0、
  最低系统版本 11.0、文本/源码与图片文档类型为 Alternate
  处理程序）与 `scripts/package_macos.sh`（release 构建、
  组装 `FlintEdit.app`、`hdiutil` 打 UDZO `.dmg` 并按
  ≤ 11 MiB 门禁判定；产物未签名、未公证）。仓库快照推送
  不保留脚本可执行位，脚本统一用 `bash` 运行。打包尚未在
  Mac 实机运行验证。

- **Markdown 预览**：`.md` / `.markdown` Tab 新增 Source / Split /
  Preview 三模式（TabBar 分段控件、`Ctrl+Shift+V`（macOS
  `Cmd+Shift+V` 代码分支）循环切换、视图菜单入口），Split 编辑实时
  刷新预览，深浅主题共用主题 token，Linux 截图验证。解析器为
  flint-core 零依赖手写实现，不引入新依赖。预览链接可点击：
  本地文档按当前文档目录解析相对路径、在新 Tab 打开，锚点定位
  到对应标题行；http/https/mailto 交系统默认程序打开，其余
  scheme 不执行只提示；目标不存在时明确提示。限制：非完整
  CommonMark（链接引用定义 / 脚注 / 公式 / Mermaid 降级文本）、
  解析上限 1 MiB；macOS 未验证。
- **图片查看**：PNG / JPEG / GIF / WebP / SVG 打开为图片 Tab
  （适配窗口 / 实际大小 / 步进缩放、棋盘格透明底、格式与尺寸与
  文件大小信息栏），不建编辑器实体、不可编辑保存。Markdown
  预览本地图片按文件目录解析相对路径真加载；远程图片不发起
  网络请求，只画占位。解码走 GPUI 图片元素既有依赖，不新增
  依赖。Linux 深浅主题截图验证（透明 PNG、SVG、Markdown
  本地图片）；macOS 未验证。
- **拖拽打开与二进制处理**：外部文件/文件夹拖入窗口打开
  （文件夹按打开仓库处理，图片走预览 Tab）；二进制文件打开为
  信息卡（魔数格式、大小、十六进制预览上限 512 字节）；二进制
  Diff 显示旧/新两侧对比，图片前后视觉对比（32 MiB 上限），
  其余为信息与十六进制对比。零新增依赖；真实拖放 GUI 与
  macOS 未验证。
- **主题偏好启动生效**：存储的 Light/Dark 主题偏好在开窗时
  应用，此前启动后仍停留在默认深色。

- **多窗口与重启恢复（审计修复批次 4）**：`Ctrl+N`（macOS `Cmd+N`，
  代码分支已实现、待 Mac 实机验证）与文件菜单「新建窗口」从任意窗口
  打开新空窗口，可在其中打开仓库；同一仓库重复打开仍只激活已有窗口。
  退出应用先保存全部仓库窗口，退出过程中的关窗不再改写
  `windows.json`，单独关窗则把该仓库移出恢复列表。无参数启动恢复
  上次的仓库窗口（几何、Tab、文件树展开目录与左栏面板随会话恢复，
  `state.json` 新增 `expanded_dirs` / `left_panel` 且兼容旧格式），
  无可恢复窗口时回退到当前目录行为。非仓库窗口（单文件 / 普通目录 /
  空窗口）不进恢复列表。
- **Blame 增强（批次 4）**：逐行注释按提交分组交替着色，未提交行
  显示 `Local` 标记，点击 Blame 行在底部抽屉打开对应提交。
- **Git Log 底部抽屉（批次 4）**：拓扑图从中心面板改为底部抽屉
  （与命令日志互斥，编辑器留在中心），新增分支选择器（全部引用 +
  本地 / 远程分支）、方向键移动选择、提交详情显示完整信息与作者 /
  日期及按目录分组的文件列表；文件历史共用同一抽屉。提交右键菜单
  新增 Reset Soft（Soft / Mixed / Hard 三档，Hard 仍有确认），
  Cherry-Pick / Revert 已实机执行验证。
- **远程分支与标签入口（批次 3）**：分支弹窗列出远程分支并可
  track-switch；分支胶囊旁常驻「标签」入口，Linux 不再只能靠
  Git Log 右键打标签。
- **提交流补齐（批次 3）**：Amend 勾选自动回填上次提交完整信息、
  取消恢复原草稿；提交信息历史从 `git log` 读最近 20 条点击回填；
  新增 Commit & Push，Push 失败时明确提示提交已保留在本地。
- **文件管理（批次 1–2）**：文件树右键新建文件 / 文件夹、重命名、
  删除（带确认，同步清理已打开 Tab 与展开记录）。
- **双许可**：FlintEdit 采用 MIT OR Apache-2.0 双许可，新增
  `LICENSE-MIT` 与 `LICENSE-APACHE`，Cargo workspace 统一声明
  `license = "MIT OR Apache-2.0"`。
- **Phase 4 — Light 主题定稿**：表面与 VCS 色逐字取自 RFC-001 §4.2；
  正文色（`#1e2026`）、次要文字（`#575e68`）与 Diff/Merge 底色是
  Phase 4 的定稿选择，不再是占位。实算最小对比度：正文 13.52、
  次要文字 5.44，全部 ≥ WCAG AA 4.5:1。强调色 `#3574f0` 配白字仅
  4.28，加深为 `#2f66d0` 后白字 5.34。默认偏好仍是跟随系统
  （`ThemePreference::System`），深浅两套按系统外观切换。
- **Phase 4 — 单层 TabBar**：Diff 不再是中心 Dock 组的独立面板，
  改做 `TabHost` 里的一个 Tab；中心组只剩 TabHost 一个面板，40px
  TabBar 是唯一 Tab 条（RFC §4.3 原意）。
- **Phase 4 — 脏标记形状化**：Tab 标题不再拼 `●`，按 `is_dirty` 在
  标题前画 8px 实心圆点；全仓功能性 Unicode 替身图标清零。
- **Phase 4 — NavRail 图标化**：轨上画 `FlintIcons` 图标 + 英文标签
  （Files / Commit / Stash / Log / Settings），不显示快捷键小字，
  快捷键保留在菜单标注与键位绑定中（Files `Folder`、Changes
  `GitBranch`、Stash `Clock`、Git Log `ClockArrowUp`、Settings
  `Settings`，不新增图标，仍为 47 个）。
- **Phase 4 — 窗口失焦态弱化**：失焦时激活 Tab / Diff 芯片文字、
  NavRail 激活项、状态栏分支徽标退为次要文字色；失败入口保持危险色。
- **Phase 4 — Settings 面板**：最初落为左栏 Dock 面板（后改为模态窗，见
  Changed），主题偏好（跟随系统 / 深色 / 浅色）、界面字号（11–18px）、
  编辑器字号（11–20px），持久化为 `app_data_dir()/settings.json`，
  改动即保存、即生效。
- **Phase 4 — 毛玻璃决策**：默认不开。Phase 0 的 macOS 实机探针从未
  跑过，无探针数据，不编造结论；探针通过后由后续 RFC 附录更新决策。
- 图标全套入仓：`assets/icons/icon.svg` 与 128 / 1024 PNG、
  `packaging/macos/FlintEdit.icns` + iconset、
  `packaging/linux/hicolor/` 各尺寸 PNG 与 scalable SVG
  （三片火花矢量版定稿）。

### Changed

- **启动性能优化**：仓库打开、窗口几何与会话快照读取移到后台
  预取线程，与 GPUI 平台初始化并行；git 定位与 `rev-parse`
  合并为一次子进程（不再先跑 `git --version` 探测）；git 子进程
  退出轮询改自适应退避（250µs 起步、上限 5ms，快速命令不再
  白等固定 10ms）；`windows.json` 进程内缓存、启动只读一次；
  同变体同字号的重复主题应用跳过。startup trace 新增
  `prefetch_done` / `prefetch_joined` / `window_closure_enter` /
  `workbench_new_done` /
  `attach_repo_done` / `restore_tabs_done` 阶段点。macOS 真机
  warm `first_render_done` 优化前 267 ms（门禁 ≤220 ms 未通过），
  优化后待复测；Linux 对照实测见 `docs/BENCHMARKS.md` 第十二节。
- **Pull 策略显式化（批次 1）**：Pull 不再依赖仓库的
  `pull.rebase` 配置，分叉时按显式策略执行；默认 Merge，Settings
  可切换 Rebase 并持久化到 `settings.json`，两种策略均已实机验证。
- **包体门禁按平台重定（2026-12-12）**：macOS `.dmg` ≤ 11 MiB，
  Linux 打包改 `.tar.xz`（xz -6）且 ≤ 11 MiB；双平台 < 8.5 MB
  是语法包之前的基线、两平台都已超，superseded（RFC-001 附录 H）。

- **Settings 改为模态窗**：设置从左栏 Dock 面板移出，不再占面板位置；
  NavRail 底部 Settings 图标（`⌘,`）与菜单“设置…”改为打开模态窗
  （`OverlayCard` + 全屏遮罩，Esc / 回车 / 关闭按钮 / 点击遮罩关闭，
  焦点往返；打开时编辑器不可交互）。内容与持久化不变（主题偏好 /
  界面字号 / 编辑器字号，`settings.json`）。附带补上 Phase 4 漏掉的
  `impl EventEmitter<SettingsEvent>`（见 RFC 附录 E）。
- **Phase 3 — 核心视图精修与虚拟化**：FileTree 换 `uniform_list`
  虚拟滚动；EditableDiff 精修（真实 hunk 范围、45° 斜线 Filler、
  图标栏、圆角 checkbox）；Changes 面板图标化（FlintIcons 44→47）；
  BranchPopover 接 OverlayCard（阴影 + 焦点恢复）；非 Git 下左 Dock
  按模式重建（彻底移出 Changes Tab）；README 修正（RFC-001 从独立
  清理清单拿掉，留作历史记录）。
- **Phase 2 — 壳层重构与无 Git 模式**：`workbench/` / `views/` 只经
  `ui_kit` 用 `gpui_kit`；overlay 接 `BoxShadow` 与系统外观订阅接线；
  NavRail（Files ⌘1 / Changes ⌘0 / Stash ⌘2，底部 Git Log ⌘9 /
  Settings ⌘,）+ 统一 40px TabBar；非 Git 模式（单文件、untitled
  草稿、普通目录）。
- **Phase 1 — Design System 底座**：`theme.rs` 重写（4 级 Dark 层级、
  半透明边框、VCS 色、双轨同步）、`FlintIcons`（44 个 Lucide 图标）、
  6 个 `ui_kit` 原语；app_id 定为 `io.github.donglua.flintedit`；
  Linux 一等兼容规划（`docs/linux.md`、`package_linux.sh`、桌面文件、
  `bench_gpui.sh --linux`）。
- **Phase 0 — 建仓迁移**：从 JetGit 迁移纯 Rust 底座
  （`flint-core` / `flint-app`），66 个文件；旧 Tauri 壳留在 JetGit
  归档，不迁移。

### Changed

- **编辑器画布底色**：深色画布此前是组件库默认近纯黑，
  与色板脱节；现随色板 `editor_bg`，当前行高亮、行号与
  gutter 同步覆写。
- **视觉层次与密度**：区域边框改半透明发丝线（靠表面色调
  分层，不再实线成格）；编辑器行号槽与编辑器同底色；浮层
  阴影改双层（环境层 + 接触层）；文件类型徽标改色调块
  （前景色低透明底 + 原色字，分深浅两档）；文件树与变更
  列表行高 20px → 26px、Git Log 行高 24px → 32px，文件树
  点击文件有选中高亮；macOS 等宽字体首选 SF Mono（缺失
  回落 Menlo）。

### Fixed

- **合并解决器入口（批次 1）**：点击冲突文件现在打开三方合并
  解决器，不再停留在空 Diff。
- **行级暂存配对（批次 1–2）**：删 / 增行勾选自动配对，只勾删除行
  不再把删除单独暂存出缺行代码。
- **全局搜索焦点（批次 2）**：编辑器聚焦时 `Ctrl+Shift+F` 第一次
  按键即可打开，Esc 可关闭。
- **状态同步（批次 2）**：提交详情随选中提交同步刷新；外部 Git
  变更后文件树字形与 Stash 角标刷新；成功命令后清除残留的失败
  文案；Settings 模态遮罩覆盖整个窗口；非 macOS 快捷键提示显示
  Ctrl 而非 `⌘`。
- **Linux 编译修复（实机 patch，8 个文件）**：`theme.rs` 删掉重复
  粘贴的残行（语法错误）；图标改名 `History`→`ClockArrowUp`、
  `Trash2`→`Trash`、`Filter`→`Funnel`（与 gpui-kit 内置 Lucide 集对齐，
  图标总数仍为 47）；`div().id(...)` 的函数返回类型改为 `Stateful<Div>`；
  `window.is_focused()`（不存在）改为 `window.is_window_active()`；
  补上 Phase 4 漏掉的 `impl EventEmitter<SettingsEvent>`。

### Known gaps — 待实机验证（未验证，不谎称通过）

- **macOS 部分验证**：全量测试（flint-app 416、flint-core 275）
  与 release 构建已在真机通过；bench 实测 warm 首帧 267 ms
  （门禁 ≤220 ms 未通过，优化后待复测）、10 Tab 内存 49 MB
  通过、双后端 `.dmg` ≤11 MiB 通过（见 `docs/BENCHMARKS.md`
  第十二节）。`Cmd+N` 与菜单、Overlay Titlebar、毛玻璃、
  中英文 IME、`.app` 双击启动与视觉基线仍待真机逐项确认。
- **Linux 内存门禁未判定**：10 Tab 内存门禁 ≤50 MB，macOS
  真机 49 MB 已通过；Linux 无 GPU VM 实测 132 MB PSS（含约
  40 MB 软件渲染栈），真 GPU Linux 待复测，门禁口径暂不动。
- **Linux 桌面验收未跑**：Wayland / X11 各一遍的字体、IME、
  xdg-desktop-portal、Vulkan、inotify、WM 快捷键与任务栏图标
  清单（见 `docs/linux.md` §6）。
- **两个仓库窗口的退出 → 无参数重启恢复**完整 GUI 循环待复验：
  关窗 / 退出恢复列表、展开目录与左栏面板已有单测，`Ctrl+N`
  新建空窗口与退出时 `expanded_dirs` / `left_panel` 落盘已在
  Linux（Xvfb + lavapipe）GUI 验证。
- 功能对齐审计仍有未对齐项（分支与修订比较、
  Diff 二进制 / 图片预览、拖拽打开、AI 扩展插槽等），逐项判定
  见 `docs/FEATURE_AUDIT.md`；v0.1.0 发布标准未达成。
- CI 迁移方案待决策（三选一，见 `docs/linux.md` §7）：glibc 2.35
  容器内构建 / 改 ubuntu-24.04 / musl 静态构建；ubuntu-22.04 将于
  2027-04-17 完全停止支持。
