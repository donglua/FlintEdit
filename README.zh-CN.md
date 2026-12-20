<p align="center">
  <img src="assets/icons/icon.svg" alt="FlintEdit 图标" width="128" height="128">
</p>

<h1 align="center">FlintEdit</h1>

<p align="center">
  <strong>看、改、审、提交。就这些。</strong><br>
  为 AI 时代做的原生编辑器——纯 Rust，约 12 MiB，内置 Git 工作台。
</p>

<p align="center">
  <a href="README.md">English</a> | 简体中文 ·
  <a href="https://github.com/donglua/FlintEdit/releases/latest">下载</a> ·
  <a href="CHANGELOG.md">更新日志</a> ·
  <a href="docs/ROADMAP.md">路线图</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/main-light.png">
  <img alt="FlintEdit 主界面" src="docs/screenshots/main-dark.png">
</picture>

<p align="center">
  下载约 <strong>12 MiB</strong> &nbsp;·&nbsp; 热启动约 <strong>150 ms</strong> &nbsp;·&nbsp; 10 个 Tab <strong>43–49 MB</strong> &nbsp;·&nbsp; <strong>没有</strong> Electron、JVM 和 WebView
</p>

## 为什么是 FlintEdit

现在越来越多的代码是 AI 写的。留在你这边的，是读它、改它、审 diff、
提交它。FlintEdit 就为这一圈而做，并且刻意停在这里：没有运行/调试
工具链，没有插件市场，没有在后台慢慢预热的索引守护进程。

它是一个纯 Rust 写的原生单二进制，基于 GPUI（Zed 的 GPU UI 框架），
支持 macOS 与 Linux。打开即用，不挡路；Git 是一等公民的界面，
不是靠扩展拼出来的。

## 亮点

- **Git 是工作台，不是插件**——Changes/Commit、Stash、Git Log 图、
  Blame 标注栏、合并冲突解决、分支对比，和你的文件共用同一条 TabBar。
  勾选文件即定义提交范围，右键即可回滚；任意两个分支只读三点对比
  （merge-base 语义），绝不动工作区。
- **AI 用在刀刃上**——一键审查已暂存（无暂存时自动回退未暂存）的
  diff，输出结构化的 Bug / Risk / Nit 结论，点击跳转 Diff；提交信息
  也可同样生成。自带 Provider 与 Key，本地存储，永不阻断提交。
- **EditPlus 级秒开**——单文件、草稿、普通非 Git 目录直接打开；
  没有仓库时 Git 控件自动收起，不拦你编辑。会话恢复窗口、Tab
  与文件树展开状态。
- **键盘优先**——命令面板（`Cmd/Ctrl+Shift+P`，模糊检索含拼音首字母）、
  全局搜索替换模态框（`Cmd/Ctrl+Shift+F`）、多光标（`Cmd/Ctrl+D`）、
  内置终端（`Ctrl+\``，带搜索与 URL 点击）。
- **小，是刻意的**——包体积、启动耗时、内存都是强制门禁
  （≤ 15 MiB、≤ 220 ms、≤ 50 MB），在 Mac 真机上实测，不是口号。
  见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)。
- **深浅双版都是一等公民**——主题跟随系统，按 WCAG AA 打磨；
  界面英文 / 简体中文，切换即时生效。

## 下载

到 [GitHub Releases](https://github.com/donglua/FlintEdit/releases/latest)
取最新版：macOS arm64 `.dmg` 或 Linux x86_64 `.tar.xz`，都在 12 MiB 以内。

macOS 版为 ad-hoc 签名、未公证，首次打开会被 Gatekeeper 拦截。
把 `FlintEdit.app` 移入「应用程序」后，右键「打开」放行，
或清除隔离标记：

```sh
xattr -cr /Applications/FlintEdit.app
```

## 里面有什么

- **编辑器**——Tree-sitter 高亮 30+ 语言（Rust、TypeScript/TSX、
  Python、Java、Kotlin、Swift、Go、C/C++、ArkTS/ETS、Markdown 等，
  无专用 grammar 的有合理降级），多光标与列选区，Markdown
  源码/分屏/预览，图片与归档（`.jar`/`.apk`/`.zip`）Tab，
  保留权限的原子保存。
- **Git**——暂存/取消暂存、Amend、Commit & Push 带提交前检查行、
  Stash、分支操作（Checkout、Rebase、Merge、重命名）、带图与提交
  详情的 Git Log、Blame 标注栏、左右/统一 Diff 带横向滚动、
  合并冲突解决器。
- **终端**——底部抽屉登录 shell，10000 行 scrollback，终端内搜索，
  URL 识别，主题跟随。
- **CLI**——`flint <file>` 打开文件，`flint <dir>` 打开工作区，
  无参数 `flint` 恢复上次窗口。

## 从源码构建

```sh
cargo run -p flint-app -- .
```

打包脚本在 `scripts/`（`package_macos.sh`、`package_linux.sh`）；
`scripts/bench_gpui.sh` 检查性能门禁。架构说明见
[RFC-001](docs/rfcs/001-bootstrap-and-ui-architecture.md)，
Linux 细节见 [docs/linux.md](docs/linux.md)。

## 许可证

**MIT OR Apache-2.0** 双许可，任选其一使用：
[MIT](LICENSE-MIT) · [Apache 2.0](LICENSE-APACHE)。
除非另行声明，提交的贡献按同一双许可授权。
