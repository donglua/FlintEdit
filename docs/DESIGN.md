# FlintEdit 设计规范

本文档定义 FlintEdit 界面的统一视觉规范：设计 token、状态语义与组件
用法。颜色取值以 `crates/flint-app/src/ui_kit/theme.rs` 的
`FlintEditColors` 为唯一来源（深浅双轨，默认跟随系统）；几何与
排版 token 同样定义在该文件（`RADIUS_*`、`SPACE_*`、`ICON_*`、
`TEXT_*` 常量）。组件代码只引用 token，不写十六进制色值与魔法
尺寸。

设计取向：Material Design 3（种子色 `#1B6EF3`），不只换配色：
表面 tonal 层级、形状圆角、状态层与组件形态四者一起按 MD3
定义；布局形态与信息密度以 Android Studio 为锚点（顶栏动作、
左工具窗与 Commit 面板、底部工具窗、状态栏），不照搬移动端
48px 触控尺寸与大留白。表面走 surface / container 五级
tonal 层级，层次靠明度阶梯与 outlineVariant 描边；primary
只作小面积指示（激活线、主按钮、计数、当前焦点），深色
primary 浅蓝底深字、浅色深蓝底白字；导航选中用
secondaryContainer pill，内容选中用 primaryContainer。
默认跟随系统。语法色保持高分离可读档。毛玻璃默认开启
（Settings 可关）：侧栏/顶底栏/NavRail 等 chrome 表面降
alpha（深色 0.62、浅色 0.66）透出窗口模糊，编辑区与浮层
保持不透明，MD3 表面层级不被模糊破坏。

本文是实现依据：与本文不一致的现有界面属于待改差距，不因
已上线而成为规范；新组件先在 `ui_kit` 原语层落地形态与
状态，再组装业务界面，不在业务代码里逐处描样式。

## 1. 表面层级

MD3 tonal 层级：深色 surface 画布、containerLow 外壳、container 卡片、containerHigh 浮层；浅色编辑器 containerLowest 白底、containerLow 外壳、container 卡片。层级顺序固定：

| 层级 | Token | Dark | Light | 用途 |
|---|---|---|---|---|
| 编辑器 | `editor_bg` | `#101318` | `#FFFFFF` | 主内容区、激活 Tab 底色 |
| 侧栏 | `sidebar_bg` | `#181C23` | `#F2F4F9` | 文件树、变更列表、提交详情等面板 |
| NavRail | `surface_rail` | `#181C23` | `#F2F4F9` | 左侧导航轨（激活项 secondaryContainer pill） |
| Chrome | `chrome_bg` | `#181C23` | `#F2F4F9` | 顶栏、TabBar、面板头、状态栏 |
| 浮层 | `surface_overlay` | `#262B35` | `#FFFFFF` | 弹窗、Popover、菜单、Toast、Tooltip |
| 分组卡片 | `surface_card` | `#1C2028` | `#ECEFF6` | 浮层 / 面板之上的分组卡片（`group_card` 原语）、空状态图标圈 |
| 输入 | `surface_input` | `#0B0E13` | `#FFFFFF` | 顶栏命令框、搜索框、提交信息输入框 |

强调色 `accent` 深色 `#ADC6FF`（onPrimary `#002E6B`）、浅色 `#1B5FD1`（白字）；浅色主文字 `#191C22`、次要/辅助文字 `#434854`、发丝边框 `#C3C7D5`。

`surface_card` 是 MD3 Filled Card 的 container 档：深色暗于
浮层 containerHigh、亮于外壳 containerLow，浅色为 container
浅灰；靠明度阶梯加 `border_subtle`（outlineVariant）描边分层，
不靠投影。

MD3 角色与本仓 token 的对应关系固定如下，不另建一套色板、
不引入第二份十六进制表：primary = `accent`、onPrimary =
`accent_fg`，primaryContainer 档 = `selection_bg`，
secondaryContainer 档 = `rail_active_bg`（前景 `rail_fg`），
surface = `editor_bg`，surfaceContainerLow = `sidebar_bg` /
`chrome_bg` / `surface_rail`，surfaceContainer =
`surface_card`，surfaceContainerHigh = `surface_overlay`，
surfaceContainerLowest = `surface_input`（浅色与编辑器同为
白底），onSurface = `text`，onSurfaceVariant =
`text_muted` / `text_secondary`，outlineVariant =
`border_subtle`，error = `danger_bg`、errorContainer =
`log_error`。增删统计不另设 chip 色板，复用 `diff_add_bg` /
`diff_del_bg` 与 VCS 语义色。Toast 不用 MD3 Snackbar 的
inverseSurface 反色形态，保持 §8 的浮层形态。

## 2. 圆角阶梯

| Token | 值 | 用途 |
|---|---|---|
| `RADIUS_SM` | 4px（MD3 xs） | 普通文本输入框、行内小元素：引用徽标、文件状态框、关闭按钮、Diff 行内标记 |
| `RADIUS_MD` | 8px（MD3 s） | 芯片（Chip）、列表行选中底、菜单项选中底 |
| `RADIUS_LG` | 12px（MD3 m） | 卡片、面板内分组、菜单 / Popover、激活 Tab 顶部圆角 |
| `RADIUS_XL` | 16px（MD3 l） | 大面板、命令面板、设置分组卡片、Toast |
| `RADIUS_2XL` | 28px（MD3 xl） | 模态对话框（确认框、设置模态外壳） |
| 全圆 | 高度的一半 | 按钮、搜索栏、NavRail/导航 pill、分段控件、分支胶囊、计数角标、脏标记圆点 |

形状按组件语义选档，不按「越大越 MD3」一律放大：搜索栏
全圆而普通输入框 4px，芯片 8px 而按钮全圆，对话框 28px
而菜单 12px。`RADIUS_2XL` 为目标 token，落地时先补入
`theme.rs` 再引用，业务代码不写 28px 魔法值。

同一组件内外层圆角遵循「外层 ≥ 内层」：28px 对话框内的
卡片用 `RADIUS_LG`、输入框用 `RADIUS_SM`、按钮全圆；
16px 分组卡片内的选项行选中底用 `RADIUS_MD`；12px 菜单
内的菜单项选中底用 `RADIUS_MD` 并左右内缩 4px。

## 3. 边框与分隔线

| Token | 用途 |
|---|---|
| `border_hairline` | 同层级内最淡分隔（列表行间、Diff 行间、文件树纵向缩进引导线） |
| `border_subtle` | 控件描边、顶栏命令框描边、卡片内分隔、引用微胶囊描边 |
| `border` | 区域边界：面板与编辑器、TabBar 与内容、面包屑栏与状态栏边界（半透明发丝线，与 `border_subtle` 同值，靠色调分层不靠实线成格） |
| `border_strong` | 浮层卡片描边、焦点环外圈 |

边框宽度统一 1px；强调指示线（激活 Tab 顶部）2px。分隔线
只用边框 token 着色，不用表面色冒充。MD3 层次优先靠 tonal
表面差，其次 outlineVariant 描边，最后才是投影：卡片与
面板零投影，菜单 / Popover 用低层投影，对话框与 Toast 用
`theme::overlay_shadow` 双层投影；不给普通列表行、工具栏
按钮加投影。

## 4. 状态语义

所有可交互元素共用同一套状态色，不按组件自创：

| 状态 | 底色 | 文字 | 说明 |
|---|---|---|---|
| 静止 | 所在表面色 | `text`（主要标签）/ `text_secondary`（次级主标签）/ `text_muted`（辅助与弱化信息） | 文件树源码目录与文件名用 `text`（目录 semibold），点文件/隐藏项与作者、时间等辅助信息用 `text_muted`，非激活 Tab 与面包屑用 `text_secondary` |
| 悬停 | 状态层 8% | `text` | 指针悬停即时反馈 |
| 焦点 | 状态层 10% + 2px `accent` 焦点环 | `text` | 键盘焦点可见，焦点环不改变布局尺寸 |
| 按下 | 状态层 10% | `text` | 点击瞬间；与悬停叠加时以按下档为准，不累加成深色块 |
| 拖拽 | 状态层 16% / `accent` 边框环 | `text` | 拖拽悬停与插入指示，见 Tab 拖拽排序 |
| 选中 | `selection_bg`（primaryContainer 档） | `text` | 文件树当前项、Git 日志选中行、菜单项、当前分支（低饱和冷蓝灰底，保证高可读性与明确焦点感） |
| 激活 | `editor_bg` + 顶部 2px `accent` 线 | `text`，加粗 | 激活 Tab；NavRail 激活项用 secondaryContainer pill + onSecondaryContainer 图标 |
| 禁用 | 容器 12% 透明度档 | 内容 38% 透明度档（落到 `text_muted`） | 无悬停、无指针手型、无状态层 |

状态层（state layer）是 MD3 的统一反馈机制：在组件自身
容器色之上叠加 on-surface / on-container 色，悬停 8%、
焦点 10%、按下 10%、拖拽 16%。现有 `surface_hover` /
`surface_active` 是这套叠加在常用表面上的预计算等价色，
继续作为 token 使用；新表面或新容器色上的悬停 / 按下态
按上述百分比推导并补对比度测试，不凭手感另调一档灰。
选中态不用状态层冒充：选中是容器色切换
（primaryContainer / secondaryContainer），状态层只叠加
在其上表达悬停与按下。文字与图标在状态层之上绘制，
不随状态层一起变淡（禁用态除外）。

状态层的叠加色按容器语义取，不统一用一档灰：Filled
（`accent` 底）叠 `accent_fg`；Tonal、NavRail 激活 pill
与 Filter 选中芯片（secondaryContainer 档）叠
`rail_fg`；`selection_bg` 选中行叠 `text`；Outlined /
Text 叠 `accent`，中性弱动作叠 `text`；NavRail 未激活项、
列表默认行、菜单项与图标按钮叠 `text`；Switch /
Checkbox 选中态的外扩状态晕叠 `accent`。预计算的
`surface_hover` / `surface_active` 只覆盖常用表面，
其余容器按上表推导。

焦点环为 2px `accent` 描边，圆角跟随宿主组件
（胶囊保持全圆、芯片与列表行保持 `RADIUS_MD` 并计入
偏移）；空间允许时外扩 2px，紧凑行内改内嵌描边，
两种画法都不改变布局尺寸。焦点环只在键盘导航与文本
输入聚焦时出现，鼠标点击列表行不残留焦点框。

`accent` 只用于：主按钮实底、激活指示线、计数角标、脏标记圆点、
拖拽悬停边框环、链接与焦点边框。不用高饱和 `accent` 作大面积实底，
不用 `accent` 色文字压在 `selection_bg` 上（对比度不足）。

危险操作：确认对话框的危险按钮用实底 `danger_bg`（MD3 error）+ `accent_fg`
（深色浅红底深字、浅色深红底白字，均过 AA）；行内危险入口用 `danger` 色文字 + `diff_del_bg`
悬停底。成功/警告分别用 `success` / `warning`，只作状态提示。

## 5. 间距

4px 基准栅格：`SPACE_1`=4、`SPACE_2`=8、`SPACE_3`=12、
`SPACE_4`=16、`SPACE_5`=20、`SPACE_6`=24。组件内边距取
8/12px，图标与文字间距 6px，列表行左右内边距 8px；文件树
与变更列表行高 26px，Git Log 行高 32px，行选中底左右各
内缩 4px。顶栏、面板头与 TabBar 高 40px 对齐；面包屑栏高
26px；状态栏高 24px。

大表面留白取阶梯大档：列表型弹窗卡片内边距 `SPACE_4`、
纵向间距 `SPACE_3`（`dialog_shell::card` 统一，标题与卡片
内边距对齐、行选中底铺满内容宽）；分组卡片内边距
`SPACE_4`、卡片间距 `SPACE_4`；设置模态内边距 `SPACE_5`，
左导航与右内容间距 `SPACE_5`；空状态留白 `SPACE_6`。
新界面只引用 `SPACE_*` 档位，不写阶梯外数值（行高、栏宽
等结构尺寸除外）。

密度按桌面工具定档，不用 MD3 移动端尺寸：

| 元素 | 尺寸 |
|---|---|
| 文件树 / 变更 / 详情文件行 | 26px 高 |
| 菜单项、列表型弹窗行 | 28px 高 |
| Git Log 提交行 | 32px 高 |
| 按钮 | 28px 高（对话框 Md 档），紧凑档 24px |
| 芯片、分支胶囊 | 24px 高 |
| 普通输入框、搜索栏 | 28px 高（顶栏搜索栏可至 32px） |
| 图标按钮 | 28×28px 命中区，图标 16px |
| NavRail | 52px 宽，激活 pill 40×34px |
| 顶栏 / 面板头 / TabBar | 40px 高 |
| 面包屑栏 / 状态栏 | 26px / 24px 高 |

命中区下限 24px（图标按钮 28px），靠内边距扩命中区、
不放大视觉形态；行高与栏高只取上表档位，新界面需要
新档位时先改本文再改代码。

## 6. 字号层级

| Token | 值 | 用途 |
|---|---|---|
| `TEXT_XS` | 11px | 状态栏、面包屑、徽标、表头、辅助说明 |
| `TEXT_SM` | 13px | 界面默认：Tab、列表行、按钮、面板头标题 |
| `TEXT_MD` | 14px | 弹窗标题、提交详情标题、空状态标题 |

编辑器等宽字号与界面字号默认均为 13px（设置范围分别为
11–20px、11–18px）。字号为逻辑像素，由系统缩放适配
HiDPI，全平台统一默认值，不按平台区分。已保存的设置值原样
保留，默认值变更只影响未保存过该字段的配置。

两档字号的覆盖区域固定划分，组件只引用
`theme::ui_font_size*` / `theme::editor_font_size*`，不写死
字号、不使用框架固定字号档位：

| 区域 | 字号 |
|---|---|
| 编辑器正文、Diff/合并代码行、Markdown 源码与预览正文 | 编辑器字号 |
| 行号、Hunk 头、Blame 栏、搜索结果代码片段、Markdown 代码块/表格 | 编辑器字号 -1 |
| Tab、列表行、按钮、面板头、顶部栏、弹窗 | 界面字号 |
| 状态栏、面包屑、表头、徽标、辅助说明、计数 | 界面字号 -2 |

Markdown 标题按编辑器字号等比偏移；Diff/合并行高为编辑器
字号 ×1.5（下限 20px，与编辑器组件行高一致），随字号同步缩放。激活态
（Tab、当前项）用加粗区分，不放大字号，避免布局跳动。
短 OID、增删计数、ahead/behind 与行号等数字列等宽对齐
（等宽字体或 tabular 数字），刷新时不因位数变化横向跳动；
字号档位只用上表三档，不引入 MD3 移动端的
titleLarge / bodyMedium 等角色名另设尺寸。

## 7. 图标

| Token | 值 | 用途 |
|---|---|---|
| `ICON_SM` | 14px | Tab 内文件微标、行内操作图标、面包屑分隔箭头 |
| `ICON_MD` | 16px | 按钮、面板头操作、NavRail 图标 |

图标为 24px viewBox、2px 描边、圆角端点的线性风格，
渲染尺寸取 `ICON_SM` / `ICON_MD`；同一工具栏内不混用
填充与描边两套风格，选中态靠 pill 底色与前景色区分、
不换图标造型。左栏各入口图标造型必须互不相像
（文件 / 提交 / 分支 / 历史 / 搜索 / 设置可一眼区分）。文件类型微标优先采用极简
符号或缩写色调块（16×16px，如 `{}`、`TS` 或语言微标；色块
形态使用 `RADIUS_SM`、前景色 14%–16% 透明度作底、原色 8px 半粗
字），颜色按语言家族固定并分深浅两档（`theme::file_badge` 按
当前变体取色）：代码蓝、配置黄、标记橙、样式紫、Markdown 青、
图片/脚本绿、其它中性灰。Diff 页微标为紫色调 `±`。禁止使用
高饱和实底色块，避免微标在列表中抢视觉。

## 8. 组件要点

- **顶部栏**：40px，`chrome_bg` 底，常驻。采用三段式布局：
  - **左侧**：项目切换器（仓库名 + 下拉箭头）+ 分支胶囊（点击开
    BranchPopover）+ 标签入口；
  - **居中**：全局命令 / 快速搜索栏（MD3 Search bar：
    全圆、`surface_input` 底 + `border_subtle` 描边，左侧
    搜索图标，占位提示「搜索文件、符号、提交或命令...
    (`⌘P`)」，点击唤起命令面板）；
  - **右侧**：Fetch / Pull / Push 紧凑图文 Ghost 动作 + 设置、
    侧栏开关图标按钮，与变更面板同步按钮同一收口。全局文本
    搜索入口在 NavRail，不与居中命令框重复。
  - macOS 为 Overlay Titlebar：系统标题栏透明，红绿灯融入顶部栏
    （左侧预留 78px、全屏收回，按钮纵向居中于 40px 栏），空白区
    拖拽移窗、双击走系统标题栏双击语义；Linux 保持原生标题栏。
    毛玻璃默认开启（Settings 可关），chrome 表面 alpha
    深色 0.62 / 浅色 0.66，编辑区与浮层不透明。
- **NavRail**：52px 宽，`surface_rail` 底。纯图标模式，不显示
  文字标签，悬停通过 Tooltip 展示名称与快捷键；上下分区：
  顶部为主视图切换（文件、提交/变更、Stash），底部为辅助入口
  （Git 日志、全局搜索、设置）。项为居中 40×34px 全圆
  pill（MD3 navigation rail indicator 的桌面缩放档）；
  轨底随主题走 `surface_rail`（深色近黑、浅色浅灰），
  非激活图标 `rail_fg_muted`，悬停叠加 8% 状态层，激活为
  secondaryContainer 档 `rail_active_bg` pill +
  onSecondaryContainer 档 `rail_fg` 图标；计数角标为
  `accent` 全圆胶囊，压在项右上角。
- **TabBar 与编辑器辅助层**：
  - **TabBar**：40px，`chrome_bg` 底。激活 Tab 为圆角卡片式：
    `editor_bg` 底、顶部 2px `accent` 线（内缩至圆角弧内、圆头
    收口，不在圆角处探出直角）、顶部 `RADIUS_LG` 圆角、
    底部与编辑区连通（无下边框分隔）、标题加粗。非激活 Tab 透明
    底、`text_muted` 文字，悬停 `surface_hover`。关闭按钮仅在
    激活或悬停时显形；脏标记为 8px `accent` 圆点，与关闭按钮
    同位互斥显示。Tab 间不画竖分隔线，靠底色与间距区分。
    Tab 溢出时横向滚动（滚轮/触控板），激活 Tab 自动滚入可见区；
    边缘出现 Chevron 箭头提示并可点击步进，右侧可固定 `+`、分栏
    切换或 Markdown 模式分段控件。
  - **Blame 标注栏**：Android Studio Annotate 形态的左侧固定列，
    组首行「作者 · 相对时间」、同提交后续行留空，按提交年龄
    着色连块，光标行高亮，悬停 Tooltip 看摘要与短 oid，点击
    跳转对应提交，右键关闭，与编辑器滚动同步。编辑器内不做
    行尾浮层注释，避免滚动时浮层与文本错位。
  - **面包屑栏**：26px，位于编辑区底部（紧邻底部面板上沿），
    `editor_bg` 融入编辑区底边 + 上沿 `border_hairline` 发丝线，
    展示 `仓库 > 目录 > 文件` 路径层级，文字 `TEXT_XS` +
    `text_secondary`。完整路径只在此显示，状态栏不重复。
- **面板头**：40px，`chrome_bg` 底 + 下 `border` 线，标题
  `TEXT_SM` 半粗正文色，右侧操作（新建文件/目录、全部折叠、
  刷新等）为弱化 Ghost 图标按钮。
- **分支胶囊**：全圆或 `RADIUS_MD` 轻胶囊，带低饱和语义微底
  （如浅绿/微冷灰底 + `border_subtle` 描边），显示分支名、
  ahead/behind 计数（`↑0 ↓0`）及快捷同步微图标，悬停提亮至
  `surface_active`；旁置次要入口（标签等）用透明或 `surface_hover`
  底 + `text_secondary`。
- **状态栏**：24px，`chrome_bg` 底 + 上 `border` 线，
  `TEXT_XS` 次要文字。左侧只显示就绪 / 后台任务状态，右侧统一
  收口编辑器与仓库元信息（`Ln / Col · UTF-8 · LF · Git: <branch>`）；
  状态片段用 `RADIUS_SM` 小块，语义色只作文字色或浅底。
- **按钮**：全圆胶囊（MD3），统一走 `FlintButton` 原语，
  四档与 MD3 一一对应，不自创第五档：
  - **Filled**（主动作）：`accent` 实底 + onPrimary 字，
    悬停 / 按下叠加状态层（`accent_hover` 为预计算档）；
    一个界面区域至多一个 Filled。
  - **Tonal**（次要强调）：secondaryContainer 档底 +
    onSecondaryContainer 字，如 Fetch / Pull / Push
    胶囊组中的主推动作。
  - **Outlined**（次要动作）：透明底 + `border_strong`
    描边 + `text` 字，悬停叠加 8% 状态层。
  - **Text / Ghost**（弱动作）：无底无边框，悬停现
    状态层；顶栏 / 面板头弱化档用 `muted(true)`（静止
    `text_secondary`、悬停提亮到 `text`），调用方不在
    `render` 后重复链 `.hover(...)`。
  尺寸：28px 高、左右内边距 12px、图标与文字间距 6px；
  对话框按钮最小宽 76px、半粗；紧凑档 24px 高只用于
  工具栏内嵌动作。禁用态按 §4（容器 12% / 内容 38%）。
  Danger 见 §4。
- **芯片与胶囊**：Chip 24px 高、`RADIUS_MD`、左右内边距
  8px，分 Assist / Filter / Input 三种语义：Filter 选中
  用 secondaryContainer 底 + 勾选图标，未选中用
  `border_subtle` 描边；引用徽标、分支胶囊是只读芯片
  变体（分支胶囊全圆，见下），不高饱和实底。计数角标
  全圆 `accent` 底，压在宿主右上角。
- **开关与选择控件**：Switch 为桌面缩放档（轨道 36×20px
  全圆，开启 `accent` 底 + onPrimary 拇指，关闭
  surfaceVariant 档底 + outline 描边 + `text_muted`
  拇指），设置项整行可点、开关只作状态指示；Checkbox
  18px、`RADIUS_SM` 内缩档（2px），选中 `accent` 实底
  + 对勾；Radio 18px 圆环，选中 `accent` 环 + 实心点。
  三者悬停都在控件外扩 28px 命中区上叠加状态层，
  不放大控件本身。
- **确认对话框**：440px 宽、`RADIUS_2XL`（28px）外壳、
  20px 内边距、12px 纵向间距；
  标题 `TEXT_MD` 半粗，正文界面字号 + `text_secondary` +
  1.45 倍行高，错误行用 `danger` 文字色；按钮取消在左、
  默认动作在右，回车确认、Esc 取消。列表型弹窗（分支 /
  标签 / 推送 / 快速打开 / 最近文件 / 定义选择）卡片内边距
  `SPACE_4`、纵向间距 `SPACE_3`，标题同为 `TEXT_MD` 半粗，
  统一走 `dialog_shell::card`，不自写卡片内边距。
- **分组卡片与分类导航**：设置类界面为「左分类导航 + 右
  卡片分组」。右栏每小节一张 `group_card`（`surface_card`
  底 + `RADIUS_XL` + `border_subtle` 描边 + `SPACE_4`
  内边距），小节标题界面字号半粗（`card_section_title`），
  选项行左右内边距 8px、上下 6px、选中 `surface_active`
  底 + `RADIUS_MD`，行间 `border_hairline` 发丝分隔线；
  左栏分类项走 `nav_item` 原语（选中 `surface_active` 底
  + `RADIUS_MD` + 半粗，未选中 `text_secondary`、悬停
  `surface_hover`）。卡片与导航样式只在 `ui_kit` 原语层
  定义，业务界面只组装内容。
- **设置模态**：720×600px 固定尺寸、`RADIUS_2XL` 外壳、
  `SPACE_5` 内边距；左栏 180px
  分类导航（外观：主题 + 字号；Git：Pull 策略），右栏卡片
  分组，底部设置文件路径说明。改动即保存即生效，Esc /
  回车关闭、点击遮罩关闭、焦点往返与其它模态一致；主体
  最小高度固定，切换分类不跳高。
- **空状态**：居中图标圈（40px，`surface_card` 底 +
  `border_subtle` 描边）+ `TEXT_MD` 半粗标题 + 次要说明，
  `SPACE_6` 留白，统一走 `empty_state` 原语。
- **输入框**：普通文本框（提交信息、重命名、设置字段）
  为 MD3 Outlined text field 桌面档：28px 高、
  `surface_input` 底 + `border` 描边 + `RADIUS_SM`，
  焦点时描边转 2px `accent` 且不改变布局；占位文字
  `text_muted`，错误态描边与辅助文字用 `danger`。
  搜索类输入不用此形态：顶栏命令框与全局搜索用全圆
  Search bar（见顶部栏），面板内定宽搜索框同为全圆。
- **菜单**：`surface_overlay` 底 + `RADIUS_LG` + 低层
  投影，菜单项 28px 高、左右内缩 4px 的 `RADIUS_MD`
  选中底，悬停 8% / 按下 10% 状态层，勾选与快捷键
  分别靠左、靠右弱化呈现，分隔线 `border_hairline`；
  危险项文字 `danger`、悬停底 `diff_del_bg`。
- **分段控件**：全圆槽（surfaceVariant 档底）+ 全圆
  选中滑块（secondaryContainer 档），段高 24px，
  选中段文字 `text` 半粗、未选中 `text_secondary`，
  如 Diff 的 `统一 | 并排`；段数超过 3 改用下拉或
  Filter 芯片组，不硬塞。
- **进度指示**：线性进度 4px 高、全圆端点，轨道
  surfaceVariant 档、指示 `accent`，统一走 `progress`
  原语（确定 / 不确定 / 分段三形，Diff 比例条为分段形）；
  不确定进度只用于无总量的后台任务，有总量用确定进度
  或计数文案。
- **浮层**：`surface_overlay` 底 + `border_strong` 描边 +
  双层投影（环境层 + 接触层，`theme::overlay_shadow`）；
  圆角按语义分档：对话框 `RADIUS_2XL`、命令面板与
  大型 Popover `RADIUS_XL`、菜单与小型 Popover
  `RADIUS_LG`；遮罩 `backdrop`。BranchPopover、
  Settings 模态与各类弹窗共用 `overlay_card` 原语
  （圆角档位为参数），不自建卡片样式。
- **Toast 通知**：锚定右下角、距右边缘与状态栏顶部各 `SPACE_4`
  （16px），宽 380px 并带 `max_w_full` 保护；`surface_overlay` 底 +
  `RADIUS_XL` + `overlay_shadow` + `border_strong` 描边（Error
  卡片用 `danger` 45% 透明度描边）；内边距上/下/左 `SPACE_3`、右
  `SPACE_2`（配合右侧幽灵关闭按钮视觉平衡），元素间距 `SPACE_3`。
  左侧为单一 22×22px 语义图标徽标（`RADIUS_SM`、语义色 14% 透明
  底 + `ICON_SM` 图标：`Info` / `Check` / `TriangleAlert` /
  `CircleDot`），不再同时叠加圆点与左边条。标题为界面字号半粗
  （1.35× 行高），合并计数 `×N` 独立为 `surface_card` + `border_subtle`
  胶囊；详情为 `TEXT_XS` + `text_secondary`（1.45× 行高）。排队提示
  收进右下角轻量 `surface_overlay` 胶囊，避免裸字浮在代码上对比度
  不足。行为维持最多 3 张可见、同文案+语义合并计数、Info/Success
  5s、Warning 8s、悬停暂停、Error 常驻。
- **列表行**（文件树、变更、搜索、快速打开、分支列表）：
  选中 `selection_bg` + `RADIUS_MD` 整行内缩底（左右统一内缩
  4px、与缩进深度无关，不另画左缘强调条；文件树点击文件即
  选中高亮），悬停叠加 8% 状态层、按下 10%，选中行
  悬停时状态层叠加在 `selection_bg` 之上；长名称单行省略号截断并
  保留右侧内边距，不硬裁切；VCS 状态色只染状态字形
  与文件名，不染整行底。文件树目录用线框文件夹图标，展开态提供
  `border_hairline` 纵向缩进引导线；**点文件、隐藏目录与被忽略项
  （如 `.idea`、`.DS_Store`）统一降权为 `text_muted`**，让业务
  源码层级一眼清晰；文件用与 Tab 同色板的扩展名微标（未知扩展名
  回落通用文件图标）。
- **Git Log 底部面板**：
  - **面板头**：标题 `Git 日志` + `accent` 计数胶囊；右侧依次为
    分支过滤下拉（单选语义不用 chip 排：触发按钮显示当前过滤，
    菜单列全部引用与全部分支、勾选当前项、点外 / Esc 关闭）、
    定宽搜索框，以及刷新 Ghost 图标按钮。
  - **表头与提交行**：列表顶部设轻量表头（`提交内容` / `作者` /
    `日期` / `Hash`，`TEXT_XS` + `text_muted`）。提交行高 32px：
    - **拓扑图**：采用**圆点节点 + 平滑贝塞尔曲线**绘制多泳道
      （八色循环），选中提交节点以双环/实心高亮区分，不使用
      生硬方点与直角折线；
    - **引用徽标**：最多显示 2 个，超量折叠为 `+n`；统一采用
      **浅底 + `border_subtle` 描边微胶囊**（本地分支淡蓝底、
      远程与折叠项中性灰底，支持附带复制/分支微图标），**禁止**
      在列表或详情中使用高饱和实底色块（如实底蓝 `origin/HEAD`）；
    - **信息列**：标题界面字号单行省略，**作者列采用纯文本定宽
      展示（不显示用户头像）**，相对日期定宽、短 OID 等宽右对齐；
      选中底左右内缩 4px + `RADIUS_MD`。底部提供「加载更多」轻量
      触发行。
  - **详情栏**：`sidebar_bg` 表面。顶栏左为「提交详情」，右为短
    OID + **一键复制图标按钮**；提交标题 `TEXT_MD` 半粗、作者与
    时间戳 `text_muted`（纯文本，无头像）、引用徽标与列表样式
    一致。变更文件区标题行包含 `变更文件 N`、语义色增删微标签
    （`+n` / `-n`）及 **红绿比例进度条（Diff Stat Bar）**；下方
    按目录分组折叠展示变更文件（26px 行），文件状态字形（`M`/`A`/`D`）
    套 `RADIUS_SM` 浅底微框，增删数右对齐用 VCS 语义色；未选中时
    右侧为 `empty_state` 占位。
  - **拓扑图紧凑化（待落地目标）**：现行常量为行高 32px、
    首轨偏移 12px、轨道步进 14px、节点半径 3.6px、线宽
    1.8px、图列上限 160px，作者 / 日期 / 短 OID 列宽
    72 / 60 / 52px。轨道只增不回收时图列会挤占提交列，
    紧凑化目标如下，落地前不视为已实现，数值以落地批次
    的实测截图为准微调：
    - 几何：轨道步进收至 11px、节点半径 3.5px、线宽
      1.5px、左右内边距各 8px；节点外加 1.5px 行底色
      Halo（普通行 `editor_bg`、选中行 `selection_bg`
      同步切换），密集连线不压圆点；命中半径独立取
      6.5px 与视觉半径解耦，整行点击同样选中。Merge
      节点用空心环、普通提交实心圆，选中节点保留同色
      外环，语义不只靠颜色区分。绘制顺序为淡化直通线
      → 普通连线（上 / 下半行三次贝塞尔，行边界切线
      竖直保证相邻行无缝衔接）→ Halo → 节点 → 溢出
      渐变遮罩与 `+N` 角标。
    - 轨道分配：新分支头与新父提交优先复用最左空槽
      （First-Fit）；父提交已在活跃轨等待时直接连线
      收敛、不开新轨；Merge 的第一父提交原地继承
      当前轨走直线，其余父提交旁轨分叉，octopus
      合并按分叉序号错开贝塞尔控制点；合并收敛、到
      根提交或浅克隆 / 过滤断点后立即释放槽位，右侧
      活跃轨逐行左移一格填洞（Shift-Left），不留
      长期空洞。不可达父提交画 0.35 倍行高的短虚线
      尾端并释放轨道；分页增量加载保留布局引擎状态
      续算，区分「未加载下一页」与「真实历史终点」，
      不整表重排导致线条跳动。排序以拓扑序为主、
      时间为辅，避免陈旧分支被拉成长直通线；连续
      超过 25 行无节点的直通线降至 32% 不透明度。
    - 列宽：图列按当前视口可见行的最大轨道数动态定宽，
      不按全量历史最大值静态占位：下限 38px（至少
      两轨），自动宽度不超过面板宽 22% 且夹在
      96–220px，自动展开上限 10 轨、超出裁剪并显示
      `+N`；变宽立即响应，变窄须差值至少两轨并经
      冷却防抖，滚动时不抖动；用户拖拽分隔线可突破
      自动上限（至面板宽 45%）。提交列弹性占满且
      最小 220px 单行省略，窄窗下优先隐藏日期、其次
      作者列，保提交标题可读。轨道色只用 `theme.rs`
      的 `lane_colors` 八色循环（按 `color_id` 取模、
      相邻轨不同色），不按分支语义另配色板。
- **Diff 对比视图**：
  - **文件头**：文件语言微标 + 相对路径；右侧提供 **`统一 | 并排`
    分段切换控件**（`RADIUS_MD` 浅底槽 + 选中滑块），并支持
    Hunk 上下跳转。
  - **代码区**：Hunk 头全宽 `diff_hunk_bg` 底 + `text_muted`
    等宽文字；新增/删除行分别带 `+`/`-` 前缀标记、整行浅语义底与
    行内词级高亮 `diff_add_inline_bg` / `diff_del_inline_bg`，
    选中行 `selection_bg`。

## 9. 对比度

正文与次要文字在全部表面（含 `surface_card` 分组卡片底：
深色次要文字 6.62:1、浅色 5.39:1，以及冷蓝灰 `selection_bg`
选中底、深炭灰 `surface_rail` 导航轨）上满足 WCAG AA
（≥4.5:1），由 `theme.rs` 的 `wcag_aa_*` 测试锁定；新增
表面或文字色必须同步扩展测试。图形元素（徽标、拓扑节点、
Diff 比例条、指示线、圆点）≥3:1。

语法高亮为自有双轨配色（`theme::syntax_colors` 整表覆写组件库
默认）：关键字、字符串、数字、函数、类型五类色相分离，深色为
低饱和粉彩档（紫 / 绿 / 青 / 蓝 / 紫灰），浅色对应深档；全部
颜色在各自编辑器底上 ≥4.5:1，由 `syntax_colors_pass_wcag_aa`
测试锁定。深色表面为带微冷调的近黑灰阶分层、浅色为中性纸面
灰阶，选中行均为低饱和冷蓝灰底，Git 拓扑泳道为八色。

语义不只靠颜色传达：Merge 节点空心环与普通节点实心圆
区分、Filter 芯片选中同时显示勾选图标、轨道溢出同时
显示 `+N` 角标、增删数带 `+` / `-` 前缀、VCS 状态带
状态字形。所有可交互控件支持键盘遍历（Tab / 方向键）
并按 §4 显示焦点环；视觉尺寸小于命中下限的控件
（拓扑节点、Checkbox、图标按钮）按 §5 扩命中区，
不放大视觉形态。

## 10. 动效

时长与缓动只用 `ui_kit::motion` 常量，调用方不自造数值：

| 场景 | 时长 | 形式 |
| --- | --- | --- |
| 弹层 / 下拉 / 模态入场 | 160ms | 淡入 + 自上方 8px 落定，ease-out cubic |
| 列表选中背景 | 120ms | 背景色渐变，ease-in-out cubic |
| Toast 入场 | 180ms | 淡入 + 自下方 6px 上浮 |
| Tab 芯片入场 | 140ms | 淡入 |

只动画透明度、边距位移与背景色，不动画布局尺寸，避免重排与
滚动跳动。入场动画全部为一次性，结束后不保留帧调度；唯一
例外是不确定进度指示段（仅后台任务进行中挂载，结束即卸载）。
系统「减少动态效果」开启时直接渲染终态。悬停色为样式瞬时
切换（GPUI 样式层无过渡），不做逐元素状态跟踪。

## 11. 落地顺序与验收

MD3 化按层推进，不逐界面零散改：

1. **Token 层**：补 `RADIUS_2XL`，状态层百分比与禁用
   透明度档进 `theme.rs` 并有单测锁定；深浅双轨同步。
2. **原语层**：`FlintButton` 四档、芯片、Search bar、
   Outlined 输入框、Switch / Checkbox / Radio、菜单项、
   分段控件在 `ui_kit` 统一形态与状态，业务界面只组装。
3. **表面层**：顶栏、NavRail、TabBar、面板头、列表行、
   对话框与设置模态按 §8 对齐圆角档位与密度表。
4. **验收**：深浅两套实跑截图（主界面、Settings、
   对话框、菜单、搜索框各一），逐项核对圆角档位、
   状态层、行高密度与入口可发现性；对比度测试全绿；
   激活 / 焦点 / 悬停切换不引起布局跳动。截图与
   §2 / §4 / §5 表格对不上即未完成，不以「看起来
   差不多」交付。
5. **拓扑图紧凑化验收**（§8 待落地目标）：布局引擎
   四条不变量有单测锁定——任意行活跃轨无重复的
   等待目标、相邻行出边与入边的（轨道、颜色）集合
   严格相等、任意行提交轨小于本行轨道数、分页加载
   下一页时前页线条零抖动且到根提交或浅克隆 /
   过滤边界后活跃轨完整释放；窄窗截图核对图列不
   超面板宽 22%、提交列至少 220px、超 10 轨显示
   `+N`。
