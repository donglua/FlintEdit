#!/usr/bin/env bash
set -euo pipefail

# macOS 打包脚本：release 构建 -> 组装 FlintEdit.app -> hdiutil 打 .dmg。
# hdiutil create 在新系统会打印弃用 WARNING，但仍可用；diskutil image
# create 的源目录语义未经真机验证，不使用，避免镜像内容结构错误。
#
# 用法: bash scripts/package_macos.sh [--version <v>] [--skip-build]
# 示例: bash scripts/package_macos.sh --version v0.1.0
#
# 产出: release-assets/FlintEdit-<ver>-macos-<arch>.dmg（UDZO 压缩）
#   .app 内容: Contents/MacOS/flint、Contents/Info.plist、
#              Contents/Resources/FlintEdit.icns
#
# 说明:
# - 只能在 macOS 上运行（依赖 hdiutil）。脚本不做代码签名与公证，
#   产出的 .app / .dmg 未签名，首次打开需在系统设置中放行。
# - 仓库快照推送不保留文件可执行位，克隆后请用 bash 运行本脚本，
#   不要依赖 ./scripts/package_macos.sh 的执行位。
# - 版本缺省从根 Cargo.toml 的 workspace.package.version 提取，
#   并写入组装后 Info.plist 的版本字段（源文件不改动）。
# - 打包完成后按 .dmg <= 11 MiB 门禁判定，超限以非零状态退出。

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

die() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

# ---- 参数解析 --------------------------------------------------------------

RAW_VERSION=""
SKIP_BUILD=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version 需要一个参数"
      RAW_VERSION="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    -h|--help)
      sed -n '4,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      die "未知参数: $1（用 --help 查看用法）"
      ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || die "本脚本只能在 macOS 上运行（依赖 hdiutil）"
command -v hdiutil >/dev/null 2>&1 || die "未找到 hdiutil"

# ---- 版本 ------------------------------------------------------------------

# 从根 Cargo.toml 的 `[workspace.package]` 段取 version。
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
  arm64) ARCH="arm64" ;;
  x86_64) ARCH="x86_64" ;;
  *) die "不支持的架构: $(uname -m)（本脚本目前只处理 arm64 / x86_64）" ;;
esac

# ---- 输入文件 --------------------------------------------------------------

PLIST_SRC="packaging/macos/Info.plist"
ICON_SRC="packaging/macos/FlintEdit.icns"
[[ -f "$PLIST_SRC" ]] || die "缺少 $PLIST_SRC"
[[ -f "$ICON_SRC" ]] || die "缺少应用图标: $ICON_SRC"

# ---- 构建 ------------------------------------------------------------------

BIN_SRC="target/release/flint"
if [[ "$SKIP_BUILD" -eq 0 ]]; then
  printf '==> 构建 flint-app（release）\n'
  cargo build -p flint-app --release
fi
[[ -f "$BIN_SRC" ]] || die "构建产物不存在: $BIN_SRC"

# ---- 组装 .app -------------------------------------------------------------

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

APP_DIR="$STAGE_DIR/FlintEdit.app"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN_SRC" "$APP_DIR/Contents/MacOS/flint"
chmod +x "$APP_DIR/Contents/MacOS/flint"
cp "$ICON_SRC" "$APP_DIR/Contents/Resources/FlintEdit.icns"

# 版本写入组装后的 Info.plist，源文件保持不变。
sed -e "s|<string>0\.1\.0</string>|<string>${VERSION}</string>|g" \
  "$PLIST_SRC" > "$APP_DIR/Contents/Info.plist"

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$APP_DIR/Contents/Info.plist" >/dev/null \
    || die "Info.plist 校验失败"
fi

BIN_BYTES="$(stat -f %z "$BIN_SRC")"
printf '    二进制: %s bytes\n' "$BIN_BYTES"

# ---- 打 .dmg ---------------------------------------------------------------

mkdir -p release-assets
DMG_PATH="release-assets/FlintEdit-${VERSION}-macos-${ARCH}.dmg"
rm -f "$DMG_PATH"

# -srcfolder 的内容成为镜像根目录：必须指向包含 FlintEdit.app 的
# staging 目录，指向 .app 本身会让镜像里只有 Contents。
DMG_STAGE="$STAGE_DIR/dmg"
mkdir -p "$DMG_STAGE"
cp -R "$APP_DIR" "$DMG_STAGE/FlintEdit.app"
ln -s /Applications "$DMG_STAGE/Applications"

printf '==> 打包 %s\n' "$DMG_PATH"
# zlib-level=9：UDZO 默认压缩级别偏低，最高级别只增加打包耗时。
hdiutil create -volname "FlintEdit" -srcfolder "$DMG_STAGE" \
  -ov -format UDZO -imagekey zlib-level=9 "$DMG_PATH" >/dev/null

# 打包后校验：挂载镜像断言根目录含 FlintEdit.app 及其可执行文件。
MOUNT_DIR="$STAGE_DIR/mount"
mkdir -p "$MOUNT_DIR"
hdiutil attach "$DMG_PATH" -nobrowse -readonly -mountpoint "$MOUNT_DIR" >/dev/null
if [[ ! -x "$MOUNT_DIR/FlintEdit.app/Contents/MacOS/flint" ]]; then
  hdiutil detach "$MOUNT_DIR" >/dev/null || true
  die ".dmg 校验失败：根目录缺少 FlintEdit.app"
fi
hdiutil detach "$MOUNT_DIR" >/dev/null
printf '    .dmg 校验: FlintEdit.app 存在\n'

DMG_BYTES="$(stat -f %z "$DMG_PATH")"
DMG_MIB="$(awk -v b="$DMG_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')"
printf '    .dmg: %s bytes（%s MiB）\n' "$DMG_BYTES" "$DMG_MIB"

# ---- 门禁判定 --------------------------------------------------------------

GATE_BYTES=$((11 * 1024 * 1024))
if [[ "$DMG_BYTES" -le "$GATE_BYTES" ]]; then
  printf 'PASS: .dmg %s MiB <= 11 MiB\n' "$DMG_MIB"
else
  printf 'FAIL: .dmg %s MiB > 11 MiB 门禁\n' "$DMG_MIB" >&2
  exit 1
fi

printf '完成: %s（未签名、未公证）\n' "$DMG_PATH"
