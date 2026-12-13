#!/usr/bin/env bash
set -euo pipefail

# 自包含 Linux 打包脚本（零第三方打包工具依赖）。
#
# 用法: ./scripts/package_linux.sh [--version <v>] [--skip-appimage]
# 示例: ./scripts/package_linux.sh --version v0.1.0
#
# 产出: release-assets/FlintEdit-<ver>-linux-<arch>.tar.xz（xz -9e 压缩）
#   内容: flint / io.github.donglua.flintedit.desktop / flint.png / install.sh
#
# 从 JetGit scripts/package_linux.sh 适配而来（Phase 1，见 docs/linux.md）：
# 二进制 jetgit → flint、包名 JetGit → FlintEdit、
# app_id com.donglua.jetgit → io.github.donglua.flintedit。
# 版本缺省从根 Cargo.toml 的 workspace.package.version 提取。
#
# 前置要求：assets/icons/128x128.png 须存在（已随图标二进制入仓），
# 缺失时脚本明确报错退出。

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

die() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

warn() {
  printf 'WARN: %s\n' "$*" >&2
}

# ---- 参数解析 --------------------------------------------------------------

RAW_VERSION=""
SKIP_APPIMAGE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version 需要一个参数"
      RAW_VERSION="$2"
      shift 2
      ;;
    --skip-appimage)
      SKIP_APPIMAGE=1
      shift
      ;;
    -h|--help)
      sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      die "未知参数: $1（用 --help 查看用法）"
      ;;
  esac
done

# ---- 版本 ------------------------------------------------------------------

# 从根 Cargo.toml 的 `[workspace.package]` 段取 version。
# 用 awk 限定段范围：Cargo.toml 里 `version` 可能出现多次（依赖、包内字段）。
extract_workspace_version() {
  awk '
    /^\[workspace\.package\]/ { in_section = 1; next }
    /^\[/ { in_section = 0 }
    in_section && /^[[:space:]]*version[[:space:]]*=/ {
      line = $0
      sub(/^[^"]*"/, "", line)
      sub(/".*$/, "", line)
      print line
      exit
    }
  ' Cargo.toml
}

if [[ -z "$RAW_VERSION" ]]; then
  RAW_VERSION="$(extract_workspace_version)"
  [[ -n "$RAW_VERSION" ]] || die "无法从 Cargo.toml 提取 workspace.package.version，请用 --version 指定"
fi

VERSION="${RAW_VERSION#v}"
[[ -n "$VERSION" ]] || die "version 不能为空"
if [[ "$VERSION" == *"/"* || "$VERSION" == *"&"* || "$VERSION" == *"|"* || "$VERSION" == *" "* ]]; then
  die "version 包含非法字符: $VERSION"
fi

# ---- 架构 ------------------------------------------------------------------

case "$(uname -m)" in
  x86_64|amd64) ARCH="x86_64" ;;
  aarch64|arm64) ARCH="aarch64" ;;
  *) die "不支持的架构: $(uname -m)（本脚本目前只处理 x86_64 / aarch64）" ;;
esac

# ---- 磁盘空间守卫 ----------------------------------------------------------

PACKAGE_MIN_FREE_KB="${PACKAGE_MIN_FREE_KB:-$((6 * 1024 * 1024))}"

if [[ "$PACKAGE_MIN_FREE_KB" -gt 0 ]]; then
  AVAIL_KB="$(df -Pk . | awk 'NR==2 {print $4}')"
  if [[ -n "$AVAIL_KB" && "$AVAIL_KB" -lt "$PACKAGE_MIN_FREE_KB" ]]; then
    die "可用磁盘空间不足：${AVAIL_KB} KB < ${PACKAGE_MIN_FREE_KB} KB。清理后重试，或设 PACKAGE_MIN_FREE_KB=0 跳过检查"
  fi
fi

# ---- 图标 ------------------------------------------------------------------

ICON_SRC="assets/icons/128x128.png"
if [[ ! -f "$ICON_SRC" ]]; then
  die "缺少应用图标: $ICON_SRC（FlintEdit 尚未补 128x128 图标，见 docs/linux.md §4）"
fi

DESKTOP_SRC="packaging/linux/io.github.donglua.flintedit.desktop"
if [[ ! -f "$DESKTOP_SRC" ]]; then
  die "缺少桌面入口模板: $DESKTOP_SRC"
fi

# ---- 构建 ------------------------------------------------------------------

printf '==> 构建 flint-app（release）\n'
cargo build -p flint-app --release

BIN_SRC="target/release/flint"
[[ -f "$BIN_SRC" ]] || die "构建产物不存在: $BIN_SRC"

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

PKG_DIR="$STAGE_DIR/flintedit"
mkdir -p "$PKG_DIR"

# 二进制产物名即 `flint`（[[bin]] name = "flint"），与 CLI 名一致。
cp "$BIN_SRC" "$PKG_DIR/flint"
chmod +x "$PKG_DIR/flint"

cp "$ICON_SRC" "$PKG_DIR/flint.png"
cp "$DESKTOP_SRC" "$PKG_DIR/io.github.donglua.flintedit.desktop"

BIN_BYTES="$(stat -c %s "$BIN_SRC" 2>/dev/null || stat -f %z "$BIN_SRC")"
printf '    二进制: %s bytes\n' "$BIN_BYTES"

# ---- install.sh ------------------------------------------------------------

# 写进用户目录，不需要 sudo。
cat > "$PKG_DIR/install.sh" <<'INSTALL_EOF'
#!/usr/bin/env bash
set -euo pipefail

# FlintEdit 用户级安装（无需 sudo）。
#
# 安装到:
#   ~/.local/bin/flint
#   ~/.local/share/icons/hicolor/128x128/apps/flint.png
#   ~/.local/share/applications/io.github.donglua.flintedit.desktop
#
# 卸载: 删除以上三个文件即可。

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/128x128/apps"
APP_DIR="$HOME/.local/share/applications"

mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"

install -m 755 "$HERE/flint" "$BIN_DIR/flint"
install -m 644 "$HERE/flint.png" "$ICON_DIR/flint.png"

# Exec 必须写成绝对路径：GNOME/KDE 图形会话的 PATH 通常不含 ~/.local/bin，
# 只写 `Exec=flint` 会导致点击图标毫无反应。
#
# 用 `|` 作分隔符，避免路径里的 `/` 需要转义。
#
# **替换串必须先转义 `\` 与 `&`**：sed 的替换串里 `&` 表示「整个匹配」，
# `\` 是转义符。若用户 HOME 为 `/home/a&b`，未转义时会产出
# `Exec="/home/aExec=flintb/..."` —— 把匹配到的 `Exec=flint` 原样插了进去。
sed_escape_replacement() {
  printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'
}

EXEC_TARGET="$(sed_escape_replacement "$BIN_DIR/flint")"
sed "s|^Exec=flint|Exec=\"$EXEC_TARGET\"|" \
  "$HERE/io.github.donglua.flintedit.desktop" > "$APP_DIR/io.github.donglua.flintedit.desktop"

# 刷新菜单与图标缓存。这两个命令在精简系统上可能不存在，失败不算错误。
update-desktop-database "$APP_DIR" 2>/dev/null || true
gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

printf 'FlintEdit 已安装。\n'
printf '  可执行文件: %s\n' "$BIN_DIR/flint"
printf '  桌面入口:   %s\n' "$APP_DIR/io.github.donglua.flintedit.desktop"

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    printf '\n注意: %s 不在 PATH 中，终端里直接敲 `flint` 会找不到。\n' "$BIN_DIR"
    printf '  可在 shell 配置里加入: export PATH="$HOME/.local/bin:$PATH"\n'
    printf '  （应用菜单里的图标不受影响，因为 Exec 已写成绝对路径。）\n'
    ;;
esac
INSTALL_EOF
chmod +x "$PKG_DIR/install.sh"

# ---- tar.xz ----------------------------------------------------------------
#
# 压缩格式 2026-12-12 改为 xz：同一二进制 gzip 约 15.0 MiB、xz -6 约
# 10.3 MiB；现用 xz -9e 再省约 0.4 MiB（只增加打包耗时）。
# Linux 包体门禁为 .tar.xz ≤ 11 MiB（见 docs/BENCHMARKS.md
# 第十一节与 RFC-001 附录 H）。解包需 xz（主流发行版默认带）。

mkdir -p release-assets
TARBALL="release-assets/FlintEdit-${VERSION}-linux-${ARCH}.tar.xz"
rm -f "$TARBALL"
# 归档路径传绝对路径，`-C` 放在文件列表之前。
# 理由：`-C` 会让后续的相对路径按新目录解释，而 GNU tar 与 bsdtar 对
# 「`-f` 给的相对归档名是否也受 `-C` 影响」处理不一致（macOS 的 bsdtar
# 不受影响，Linux 的 GNU tar 存在按新目录解析的历史行为）。用绝对路径
# 可以彻底消除这个歧义——本脚本的目标平台恰恰是 Linux。
command -v xz >/dev/null 2>&1 || die "缺少 xz，无法产出 .tar.xz（Debian/Ubuntu: sudo apt install xz-utils）"
XZ_OPT=-9e tar -cJf "$REPO_ROOT/$TARBALL" -C "$STAGE_DIR" flintedit
[[ -f "$TARBALL" ]] || die "打包失败：未生成 $TARBALL"

TAR_BYTES="$(stat -c %s "$TARBALL" 2>/dev/null || stat -f %z "$TARBALL")"
printf '==> 产出 %s (%s bytes)\n' "$TARBALL" "$TAR_BYTES"

# 门禁判定与 macOS 脚本一致：.tar.xz ≤ 11 MiB，超限非零退出。
GATE_BYTES=$((11 * 1024 * 1024))
TAR_MIB="$(awk -v b="$TAR_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')"
if [[ "$TAR_BYTES" -le "$GATE_BYTES" ]]; then
  printf 'PASS: .tar.xz %s MiB <= 11 MiB\n' "$TAR_MIB"
else
  printf 'FAIL: .tar.xz %s MiB > 11 MiB 门禁\n' "$TAR_MIB" >&2
  exit 1
fi

# ---- AppImage（可选） ------------------------------------------------------

if [[ "$SKIP_APPIMAGE" -eq 1 ]]; then
  printf '==> AppImage: 已按 --skip-appimage 跳过\n'
elif command -v appimagetool >/dev/null 2>&1; then
  printf '==> 生成 AppImage\n'
  APPDIR="$STAGE_DIR/AppDir"
  mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/icons/hicolor/128x128/apps"
  cp "$PKG_DIR/flint" "$APPDIR/usr/bin/flint"
  cp "$PKG_DIR/flint.png" "$APPDIR/flint.png"
  cp "$PKG_DIR/flint.png" "$APPDIR/usr/share/icons/hicolor/128x128/apps/flint.png"
  # AppImage 要求 AppDir 根上有 AppRun 与 .desktop。
  cp "$PKG_DIR/io.github.donglua.flintedit.desktop" "$APPDIR/io.github.donglua.flintedit.desktop"
  cat > "$APPDIR/AppRun" <<'APPRUN_EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/flint" "$@"
APPRUN_EOF
  chmod +x "$APPDIR/AppRun"

  APPIMAGE="release-assets/FlintEdit-${VERSION}-linux-${ARCH}.AppImage"
  if ARCH="$ARCH" appimagetool "$APPDIR" "$APPIMAGE"; then
    printf '==> 产出 %s\n' "$APPIMAGE"
  else
    warn "appimagetool 执行失败；主产物 .tar.xz 不受影响"
  fi
else
  # 不阻断：主产物已经产出，AppImage 只是可选增强。
  printf '==> AppImage: n/a（未安装 appimagetool）\n'
fi

printf '==> 完成\n'
