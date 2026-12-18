#!/usr/bin/env bash
set -euo pipefail

# macOS 打包脚本：release 构建 -> 组装 FlintEdit.app -> diskutil 打 .dmg。
# hdiutil 在新系统已弃用（打印 WARNING）；默认用 diskutil image
# create/attach 与 diskutil eject。旧系统无 diskutil image 时，
# 用 --use-hdiutil 回退到 hdiutil 路径。
#
# 用法: bash scripts/package_macos.sh [--version <v>] [--skip-build]
#       [--use-hdiutil]
# 示例: bash scripts/package_macos.sh --version v0.2.0
#
# 产出: release-assets/FlintEdit-<ver>-macos-<arch>.dmg（UDZO 压缩）
#   .app 内容: Contents/MacOS/flint、Contents/Info.plist、
#              Contents/Resources/FlintEdit.icns
#
# 说明:
# - 只能在 macOS 上运行。脚本对 .app 做 ad-hoc 签名
#   （codesign --sign -），不做开发者签名与公证。ad-hoc
#   签名封口 bundle 内容，带隔离标记下载时 Gatekeeper
#   按「无法验证开发者」拦截（右键「打开」或系统设置中
#   放行）；无签名封口时会被误报为「已损坏」。
# - 仓库快照推送不保留文件可执行位，克隆后请用 bash 运行本脚本，
#   不要依赖 ./scripts/package_macos.sh 的执行位。
# - 版本缺省从根 Cargo.toml 的 workspace.package.version 提取，
#   并写入组装后 Info.plist 的版本字段（源文件不改动）。
# - 打包完成后按 .dmg <= 15 MiB 门禁判定，超限以非零状态退出。
# - 可选环境变量（默认不启用，保持本地 ad-hoc 行为不变）：
#     CODESIGN_IDENTITY     Developer ID Application 签名身份
#     CODESIGN_ENTITLEMENTS 可选 entitlements plist 路径（需配合 CODESIGN_IDENTITY）
#     NOTARY_PROFILE        xcrun notarytool 的 keychain profile（需配合 CODESIGN_IDENTITY）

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
USE_HDIUTIL=0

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
    --use-hdiutil)
      USE_HDIUTIL=1
      shift
      ;;
    -h|--help)
      sed -n '4,27p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      die "未知参数: $1（用 --help 查看用法）"
      ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || die "本脚本只能在 macOS 上运行"
if [[ "$USE_HDIUTIL" -eq 1 ]]; then
  command -v hdiutil >/dev/null 2>&1 || die "未找到 hdiutil"
else
  command -v diskutil >/dev/null 2>&1 || die "未找到 diskutil（旧系统可用 --use-hdiutil 回退）"
fi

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
command -v plutil >/dev/null 2>&1 || die "未找到 plutil，无法写入 Info.plist 版本号"
cp "$PLIST_SRC" "$APP_DIR/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$VERSION" "$APP_DIR/Contents/Info.plist" \
  || die "写入 CFBundleShortVersionString 失败"
plutil -replace CFBundleVersion -string "$VERSION" "$APP_DIR/Contents/Info.plist" \
  || die "写入 CFBundleVersion 失败"
plutil -lint "$APP_DIR/Contents/Info.plist" >/dev/null \
  || die "Info.plist 校验失败"

# ad-hoc 签名封口整个 bundle（Info.plist 改写后必须最后签）。
# 无签名封口的 .app 带隔离标记时 Gatekeeper 报「已损坏」；
# ad-hoc 签名后改为「无法验证开发者」，可右键「打开」放行。
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
CODESIGN_ENTITLEMENTS="${CODESIGN_ENTITLEMENTS:-}"
NOTARY_PROFILE="${NOTARY_PROFILE:-}"
if [[ -n "$NOTARY_PROFILE" && -z "$CODESIGN_IDENTITY" ]]; then
  die "NOTARY_PROFILE 需要同时设置 CODESIGN_IDENTITY"
fi
if [[ -n "$CODESIGN_ENTITLEMENTS" && ! -f "$CODESIGN_ENTITLEMENTS" ]]; then
  die "CODESIGN_ENTITLEMENTS 文件不存在: $CODESIGN_ENTITLEMENTS"
fi

command -v codesign >/dev/null 2>&1 || die "未找到 codesign"
if [[ -n "$CODESIGN_IDENTITY" ]]; then
  printf '==> Developer ID 签名 FlintEdit.app\n'
  SIGN_ARGS=(--force --options runtime --timestamp --sign "$CODESIGN_IDENTITY")
  if [[ -n "$CODESIGN_ENTITLEMENTS" ]]; then
    SIGN_ARGS+=(--entitlements "$CODESIGN_ENTITLEMENTS")
  fi
  codesign "${SIGN_ARGS[@]}" "$APP_DIR" \
    || die "Developer ID 签名失败"
else
  printf '==> ad-hoc 签名 FlintEdit.app\n'
  codesign --force --deep --sign - "$APP_DIR" \
    || die "ad-hoc 签名失败"
fi
codesign --verify --deep --strict "$APP_DIR" \
  || die "签名校验失败"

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
if [[ "$USE_HDIUTIL" -eq 1 ]]; then
  # zlib-level=9：UDZO 默认压缩级别偏低，最高级别只增加打包耗时。
  hdiutil create -volname "FlintEdit" -srcfolder "$DMG_STAGE" \
    -ov -format UDZO -imagekey zlib-level=9 "$DMG_PATH" >/dev/null
else
  # 源目录内容成为镜像根目录，与 hdiutil -srcfolder 语义一致：
  # staging 含 FlintEdit.app 与 Applications 链接。
  diskutil image create from --format UDZO --volumeName "FlintEdit" \
    "$DMG_STAGE" "$DMG_PATH" >/dev/null
fi

# 打包后校验：挂载镜像断言根目录含 FlintEdit.app 及其可执行文件。
MOUNT_DIR="$STAGE_DIR/mount"
mkdir -p "$MOUNT_DIR"
attach_dmg() {
  if [[ "$USE_HDIUTIL" -eq 1 ]]; then
    hdiutil attach "$DMG_PATH" -nobrowse -readonly -mountpoint "$MOUNT_DIR" >/dev/null
  else
    diskutil image attach --readOnly --mountOptions nobrowse \
      --mountPoint "$MOUNT_DIR" "$DMG_PATH" >/dev/null
  fi
}
detach_dmg() {
  if [[ "$USE_HDIUTIL" -eq 1 ]]; then
    hdiutil detach "$MOUNT_DIR" >/dev/null
  else
    diskutil eject "$MOUNT_DIR" >/dev/null
  fi
}
attach_dmg
if [[ ! -x "$MOUNT_DIR/FlintEdit.app/Contents/MacOS/flint" ]]; then
  detach_dmg || true
  die ".dmg 校验失败：根目录缺少 FlintEdit.app/Contents/MacOS/flint"
fi
if ! codesign --verify --deep --strict "$MOUNT_DIR/FlintEdit.app"; then
  detach_dmg || true
  die ".dmg 校验失败：FlintEdit.app 签名校验未通过"
fi
detach_dmg
printf '    .dmg 校验: FlintEdit.app 存在且签名有效\n'

# 公证并装订票据后再测体积，门禁判定的是最终交付的 .dmg。
if [[ -n "$NOTARY_PROFILE" ]]; then
  command -v xcrun >/dev/null 2>&1 || die "未找到 xcrun，无法公证"
  printf '==> 提交公证 %s\n' "$DMG_PATH"
  xcrun notarytool submit "$DMG_PATH" --keychain-profile "$NOTARY_PROFILE" --wait \
    || die "notarytool 公证失败"
  xcrun stapler staple "$DMG_PATH" \
    || die "stapler 装订公证票据失败"
  xcrun stapler validate "$DMG_PATH" \
    || die "stapler 校验失败"
fi

DMG_BYTES="$(stat -f %z "$DMG_PATH")"
DMG_MIB="$(awk -v b="$DMG_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')"
printf '    .dmg: %s bytes（%s MiB）\n' "$DMG_BYTES" "$DMG_MIB"

# ---- 门禁判定 --------------------------------------------------------------

GATE_BYTES=$((15 * 1024 * 1024))
if [[ "$DMG_BYTES" -le "$GATE_BYTES" ]]; then
  printf 'PASS: .dmg %s MiB <= 15 MiB\n' "$DMG_MIB"
else
  printf 'FAIL: .dmg %s MiB > 15 MiB 门禁\n' "$DMG_MIB" >&2
  exit 1
fi

if [[ -n "$NOTARY_PROFILE" ]]; then
  printf '完成: %s（已签名并公证）\n' "$DMG_PATH"
elif [[ -n "$CODESIGN_IDENTITY" ]]; then
  printf '完成: %s（Developer ID 签名、未公证）\n' "$DMG_PATH"
else
  printf '完成: %s（ad-hoc 签名、未公证）\n' "$DMG_PATH"
fi
