#!/usr/bin/env bash
#
# gpui-pre vs gpui-fast 四维 A/B 压测（RFC-003 §3.3 增强版）。
#
# 四个维度（与 docs/BENCHMARKS.md 的门禁表一一对应）：
#   1. 包体     —— 裸二进制与 .dmg 体积（Linux 变体：.tar.xz 体积，见 --linux）
#   2. 冷启动   —— 进程启动到窗口出现（外部口径）+ 应用内 first_render_done
#   3. 内存     —— 10 Tab 稳态 phys_footprint（惰性恢复 / eager 恢复双口径）
#   4. 滚动     —— 大 Diff（夹具实测 10,402 行变更）连续滚动的 CPU 与峰值内存
#
# 设计约束（**改动本文件前先读这几条**）：
# - **只记录实测值，不推算。** 任何采不到的数字写 `n/a` 并说明原因，
#   绝不用「按经验估算」填空 —— 那正是上一版 BENCHMARKS 里被标注为
#   「推算，非实测」的部分，留着反而误导。
# - **cold 与 warm 绝不混算。** 第 1 轮（构建后首次）标 `cold`，第 2/3 轮标
#   `warm`；均值只对 warm 求，且明确打印分母轮数。cold 单列。
# - 两个后端各用独立 `target-dir`，避免互相复用产物（feature 不同，
#   共用目录会反复全量重编，且容易混入错误产物）。
# - 内存一律用 `footprint -p <pid>` 的 `phys_footprint`，不用 `ps` 的 RSS。
# - **只往 target/ 里写**（夹具、日志、采样、dmg）。唯一的例外是系统工具
#   自己会碰的系统缓存 —— 本脚本不写 `/tmp`，也不写真实
#   `~/Library/Application Support/FlintEdit`（压测用隔离 HOME，见 §3.3 需求 3）。
#
# §3.3 三条硬约束 → 实现函数的映射：
#   1. 磁盘前置守卫      → `df_free_kb` / `disk_guard`
#   2. 冷/热双口径 3 轮  → `launch_and_wait_window`（外部 + 应用内双记录）
#                          `measure_startup_rounds`（分轮打印 + warm-only 均值）
#                          `parse_trace_stage` / `trace_stage_ms` / `print_trace_breakdown`
#   3. 10 Tab 稳态夹具   → `prepare_fixture`（编排）
#                          `build_fixture_repo` / `write_grammar_table`（造仓与 5,000+ 行 Diff）
#                          `session_dir_name` / `fnv1a64_hex`（与 Rust 同口径的会话目录名）
#                          `seed_session_snapshot` / `check_state_json`（隔离 HOME 里播种快照）
#                          `measure_steady_state_10tab`（RENDER_SETTLE_SECS 后采内存）
#
# 用法：
#   ./scripts/bench_gpui.sh              # 全量：两个后端 + 3 轮启动 + 10 Tab + dmg
#   ./scripts/bench_gpui.sh --no-dmg     # 跳过 dmg（无 hdiutil 或只想看二进制）
#   ./scripts/bench_gpui.sh --bin-only   # 只测二进制体积与冷/热启动（不测内存）
#   ./scripts/bench_gpui.sh --fixture-only  # 只造夹具并打印路径（不需要 6GB 磁盘）
#   ./scripts/bench_gpui.sh --linux        # Linux 变体：默认后端 gpui-pre + 3 轮启动 + 10 Tab
#                                           # + .tar.xz 体积门禁（跳过 .dmg 与 gpui-fast A/B；
#                                           # 窗口出现用 xdotool 轮询，内存用 PSS 口径，
#                                           # 见 phys_footprint_mb 的 Linux 分支）
#
# 环境变量（都有合理默认，仅调试/冒烟时才需要动）：
#   BENCH_MIN_FREE_KB         磁盘守卫阈值（KB）。默认：全量 6*1024*1024，仅夹具 64*1024
#                             （`--fixture-only` 不跑 cargo 构建，用 64MB 夹具预算；
#                              显式设置本变量时两种模式都按它判，便于验证守卫本身）
#   RENDER_SETTLE_SECS        渲染稳定等待秒数，默认 12
#   SCROLL_SECS               滚动采样窗口秒数，默认 10
#   BENCH_ROUNDS              启动轮数，默认 3（正式基线必须是 3，改小只用于冒烟）
#   APPEAR_TIMEOUT_SECS       等窗口出现的超时秒数，默认 20
#
# macOS 自带 /bin/bash 是 3.2：本文件刻意不用关联数组、不用 ${var^^}、
# 不用 mapfile —— 那些在 3.2 上要么语法错要么行为不同，而用户很可能就是
# 直接 `./scripts/bench_gpui.sh` 让 shebang 走 /bin/bash。

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO_ROOT"

# ---------------------------------------------------------------------------
# 参数与常量
# ---------------------------------------------------------------------------

DO_DMG=1
BIN_ONLY=0
FIXTURE_ONLY=0
DO_LINUX=0
# 包体门禁按平台重定（2026-12-12 定稿，RFC-001 附录 H）：macOS .dmg
# ≤ 11 MiB（语法包后实测约 9.92 MiB），Linux .tar.xz ≤ 11 MiB
# （xz -6 实测约 10.3 MiB）。双平台 < 8.5 MB 是语法包之前的基线，
# 两平台都已超，superseded。
DMG_MAX_BYTES=$(( 11 * 1024 * 1024 ))
TAR_XZ_MAX_BYTES=$(( 11 * 1024 * 1024 ))

usage() {
  cat <<'EOF'
用法: ./scripts/bench_gpui.sh [--no-dmg | --bin-only | --fixture-only]

  --no-dmg        只测二进制与启动/内存，不打包 .dmg
  --linux         Linux 变体：跳过 .dmg，改测 .tar.xz 体积门禁（见 bench_linux_package）
  --bin-only      只测二进制体积与冷/热启动，不测内存与滚动
  --fixture-only  只造 10 Tab 夹具并打印路径（不跑 cargo，不需要 6GB 磁盘）
  -h, --help      显示本帮助

环境变量: BENCH_MIN_FREE_KB / RENDER_SETTLE_SECS / SCROLL_SECS /
          BENCH_ROUNDS / APPEAR_TIMEOUT_SECS（详见脚本头部注释）
EOF
}

for arg in "$@"; do
  case "$arg" in
    --no-dmg) DO_DMG=0 ;;
    --linux) DO_LINUX=1; DO_DMG=0 ;;
    --bin-only) BIN_ONLY=1; DO_DMG=0 ;;
    --fixture-only) FIXTURE_ONLY=1; DO_DMG=0 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "未知参数: $arg" >&2; usage >&2; exit 2 ;;
  esac
done

# 采样等待时间：必须等窗口真正渲染出内容再测内存。
# 提前测会读到几乎空的地址空间（实测 dev 构建首帧需 4~8 秒）。
RENDER_SETTLE_SECS="${RENDER_SETTLE_SECS:-12}"
# 滚动采样窗口。
SCROLL_SECS="${SCROLL_SECS:-10}"
# 启动轮数：§3.3 要求 3 轮（第 1 轮 cold，第 2/3 轮 warm）。
BENCH_ROUNDS="${BENCH_ROUNDS:-3}"
# 等窗口出现的上限。注意这个上限只负责「别死等」，不参与计时：
# 真正上报的耗时是 t1-t0 实测差，超时上限的 1 秒粒度不会污染数字。
APPEAR_TIMEOUT_SECS="${APPEAR_TIMEOUT_SECS:-20}"

# 磁盘守卫阈值（KB）。6GB 是全量压测的底线：两个后端各一份 release 依赖树，
# 外加 dmg 暂存目录；不足就会在链接阶段撞 os error 28，白等半小时。
BENCH_MIN_FREE_KB_FULL="${BENCH_MIN_FREE_KB:-$(( 6 * 1024 * 1024 ))}"
# `--fixture-only` 只造几十 KB 的夹具、不跑 cargo，因此默认按夹具预算判。
# 但**显式设置 BENCH_MIN_FREE_KB 时两种模式都用它** —— 否则守卫逻辑本身无法被测试。
BENCH_MIN_FREE_KB_FIXTURE="${BENCH_MIN_FREE_KB:-$(( 64 * 1024 ))}"

# 所有产物统一落在 target/ 下：夹具、隔离 HOME、日志、采样文件。
BENCH_REPO="$REPO_ROOT/target/bench-repo"
BENCH_HOME="$REPO_ROOT/target/bench-home"
BENCH_LOGS="$REPO_ROOT/target/bench-logs"

# 10 个夹具 Tab（相对仓库根）。覆盖 Rust / TS(TSX) / JSON / TOML，
# 其中 `src/generated/grammar_table.rs` 是那个 ≥5,000 行 worktree Diff 的文件。
FIXTURE_TAB_PATHS=(
  "src/main.rs"
  "src/lib.rs"
  "src/editor/buffer.rs"
  "src/generated/grammar_table.rs"
  "web/src/app.ts"
  "web/src/components/DiffView.tsx"
  "web/src/api/client.ts"
  "package.json"
  "tsconfig.json"
  "Cargo.toml"
)
FIXTURE_ACTIVE_INDEX=0
BIG_DIFF_REL_PATH="src/generated/grammar_table.rs"
BIG_DIFF_LINES=5200

# 由 prepare_fixture 赋值，先给初值免得 set -u 在别的路径上炸。
# BENCH_REPO_CANON 是应用侧认的那个仓库键（git rev-parse 的输出）；
# BIG_DIFF_ACTUAL_LINES 是 git numstat 实测出来的变更行数（不是 BIG_DIFF_LINES 的推算）。
BENCH_REPO_CANON=""
BIG_DIFF_ACTUAL_LINES=0

log() { printf '\n=== %s ===\n' "$*"; }

die() { printf '\n错误：%s\n' "$*" >&2; exit 1; }

# 环境变量必须是十进制非负整数；否则在跑到一半时被 set -e 打断。
require_uint() {
  local name="$1" value="$2"
  case "$value" in
    ''|*[!0-9]*) die "$name 必须是非负整数，当前值：$value" ;;
  esac
}

# ---------------------------------------------------------------------------
# §3.3 需求 1：磁盘前置守卫
# ---------------------------------------------------------------------------

# 打印目录所在文件系统的可用空间（KB）；读不到则返回非 0。
#
# 必须对**真正要写盘的目录**取 df，而不是一律对 `.` 取：target/ 被
# target-dir 指到别的卷（或同卷但挂载点不同）时，对 `.` 的判断毫无意义。
# 目录还不存在就往上找到最近的已存在祖先——这正是「即将写入的那个卷」。
df_free_kb() {
  local dir="$1" line probe
  probe="$dir"
  while [[ ! -d "$probe" ]] && [[ "$probe" != "/" ]] && [[ -n "$probe" ]]; do
    probe=$(dirname "$probe")
  done
  # 优先 `-P`：POSIX 输出格式，保证设备名过长时不折行把列号打乱。
  line=$(df -k -P "$probe" 2>/dev/null | awk 'NR==2 {print $4}') || true
  if [[ -z "$line" ]]; then
    line=$(df -k "$probe" 2>/dev/null | awk 'NR==2 {print $4}') || true
  fi
  case "$line" in
    ''|*[!0-9]*) return 1 ;;
  esac
  printf '%s' "$line"
}

# 可用空间低于阈值就退出码 1，并给出清理建议。
# 宁可开跑前失败，也不要编到链接阶段才撞 `os error 28`（RFC-003 §5 失败模式表）。
#
# 参数：阈值(KB)、模式名、受检目录。
disk_guard() {
  local limit_kb="$1" mode="$2" check_dir="$3" free_kb
  case "$limit_kb" in
    ''|*[!0-9]*) die "BENCH_MIN_FREE_KB 必须是非负整数（单位 KB），当前值：$limit_kb" ;;
  esac

  if ! free_kb=$(df_free_kb "$check_dir"); then
    # 守卫读不到空间说明环境本身异常。这里**失败关闭**：放行可能让一次
    # 半小时的构建死在链接阶段。确知空间充足时用 BENCH_MIN_FREE_KB=0 显式跳过。
    die "无法用 df 读取 $check_dir 的可用空间，拒绝开始（$mode）。可先手工确认磁盘；确知空间充足时设 BENCH_MIN_FREE_KB=0 跳过守卫。"
  fi

  printf '磁盘守卫[%s]：%s 可用 %s KB（约 %s MiB），要求 ≥ %s KB（约 %s MB）\n' \
    "$mode" "$check_dir" "$free_kb" "$(( free_kb / 1024 ))" "$limit_kb" "$(( limit_kb / 1024 ))"

  if (( free_kb < limit_kb )); then
    cat >&2 <<EOF

可用空间不足，直接退出（exit 1）。缺口约 $(( (limit_kb - free_kb) / 1024 )) MB。

清理建议（按收益从大到小，均可安全执行）：
  du -sh target/* src-tauri/target 2>/dev/null | sort -h   # 先看清占位
  rm -rf target/debug                                       # dev 产物，最占地方
  rm -rf src-tauri/target                                   # 旧 Tauri 壳产物
  cargo clean -p flint-app                                 # 只清本包
  df -h .                                                   # 确认后再重跑

不要用估算值回填 docs/BENCHMARKS.md —— 空间不够就先清理，再重跑。
EOF
    exit 1
  fi
}

# ---------------------------------------------------------------------------
# 工具函数
# ---------------------------------------------------------------------------

# 毫秒时间戳。macOS 的 date 不支持 %N，因此走已有的 python3 依赖。
now_ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

# 路径归一化成物理路径（解析符号链接）。macOS 上 /var 与 /private/var
# 指同一位置但字面不同，不归一化就会把会话写到别的目录名里。
canonicalize_path() {
  local p="$1" out
  if [[ -d "$p" ]]; then
    if out=$(cd "$p" && pwd -P); then
      printf '%s' "$out"
      return 0
    fi
  fi
  printf '%s' "$p"
}

# FNV-1a 64 位，与 crates/flint-core/src/session.rs 的 `repo_dir_name` 逐字节一致。
#
# 为什么要用 bash 复刻而不是调 python3：这个函数会被调用多次，且必须在
# 没有 python3 的极端环境里也能定位会话目录。实现上绕开两处 bash 陷阱：
#   1. 不能用 `${var:i:1}` 取字符再 `printf '%d' "'$c"` —— 那是**字符**语义，
#      遇到中文/emoji 会把码位截成字节不同的值；Rust 侧是对 `as_bytes()` 做
#      FNV，所以必须用 `od -tu1` 取**字节**。
#   2. 64 位乘法的溢出回绕不用担心：bash 的整数是 intmax_t，按 2^64 取模的
#      结果与 Rust 的 `wrapping_mul` 在补码下逐位相同（已用 127 组随机路径
#      对照 python3 验证，含非 ASCII 与反斜杠）。
fnv1a64_hex() {
  local s="$1" bytes b
  local hash=0xcbf29ce484222325
  bytes=$(printf '%s' "$s" | od -An -v -tu1)
  for b in $bytes; do
    hash=$(( (hash ^ b) * 0x100000001b3 ))
  done
  printf '%016x' "$hash"
}

# 仓库路径 → 会话目录名，格式 `{hash:016x}-{tail}`。
# tail = 去掉尾部路径分隔符后的 basename，过滤到 [A-Za-z0-9._-]，取前 24 字符；
# tail 为空则只留 hash。**必须与 Rust 严格同口径**，否则应用读不到我们播种的快照，
# 10 Tab 夹具就静默失效（应用会当成首次打开，一个 Tab 都不恢复）。
session_dir_name() {
  local repo_path="$1"
  local trimmed tail_a tail_b tail_src tail="" i n c hash
  hash=$(fnv1a64_hex "$repo_path")

  trimmed="$repo_path"
  # Rust 是 `trim_end_matches(['/', '\\'])`：只剥尾部分隔符，两种分隔符都算。
  while [[ "$trimmed" == */ || "$trimmed" == *\\ ]]; do
    trimmed="${trimmed%?}"
  done

  # Rust 是 `rsplit(['/', '\\']).next()`：取最后一个分隔符之后的部分。
  # 先分别按 / 和 \ 切，取较短的那个 —— 较短的那一段正是「最后出现的分隔符」之后的部分。
  tail_a="${trimmed##*/}"
  tail_b="${trimmed##*\\}"
  if (( ${#tail_b} < ${#tail_a} )); then
    tail_src="$tail_b"
  else
    tail_src="$tail_a"
  fi

  n=${#tail_src}
  i=0
  while (( i < n )) && (( ${#tail} < 24 )); do
    c="${tail_src:$i:1}"
    # 显式枚举 ASCII 字符，避免非 C locale 下 `[A-Za-z]` 匹配非 ASCII 字母。
    case "$c" in
      [abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-]) tail="$tail$c" ;;
    esac
    i=$(( i + 1 ))
  done

  if [[ -z "$tail" ]]; then
    printf '%s' "$hash"
  else
    printf '%s-%s' "$hash" "$tail"
  fi
}

# ---------------------------------------------------------------------------
# §3.3 需求 3：10 Tab 稳态夹具
# ---------------------------------------------------------------------------

# 读 stdin 写入目标文件（配合 heredoc 使用，保证夹具内容逐字节固定）。
write_file() {
  local path="$1"
  mkdir -p "$(dirname "$path")"
  cat > "$path"
}

# 生成 5,200 行规模的大文件。base / modified 两个变体**逐行同构、内容不同**，
# 因此 `git diff` 一定是 5,200 删 + 5,200 增，行数稳定可断言（不靠估算）。
write_grammar_table() {
  local path="$1" variant="$2" i
  mkdir -p "$(dirname "$path")"
  {
    printf '//! 压测夹具：模拟一张生成出来的大语法表（%s 变体）。\n' "$variant"
    printf '//! 这个文件唯一的职责是让 worktree 里存在一个 5,000+ 行的 Diff。\n\n'
    printf 'pub const RULES: &[(&str, &str)] = &[\n'
    i=0
    while (( i < BIG_DIFF_LINES )); do
      printf '    ("rule_%04d", "%s"),\n' "$i" "$variant"
      i=$(( i + 1 ))
    done
    printf '];\n'
  } > "$path"
}

# 所有 git 调用的唯一入口：固定住配置来源与环境，不受调用者 shell 影响。
#
# 只改环境、不改用户的任何文件。`GIT_CONFIG_GLOBAL=/dev/null` 让全局配置
# 读起来永远是空；`GIT_CONFIG_NOSYSTEM=1` 关掉 /etc/gitconfig。
# `GIT_TERMINAL_PROMPT=0` 与 FlintEdit 侧一致 —— 无控制终端时绝不挂住等密码。
git_bench() {
  GIT_CONFIG_NOSYSTEM=1 \
  GIT_CONFIG_GLOBAL=/dev/null \
  GIT_TERMINAL_PROMPT=0 \
  GIT_ASKPASS=/bin/false \
  GIT_PAGER=cat \
  git "$@"
}

# 造一个自包含的合成 git 仓库：10 个文件（Rust / TS / JSON / TOML），
# 全部先提交成 base，再把大文件改成 modified —— worktree 里只留 1 个改动文件、
# 一个 ≥5,000 行 Diff，正是滚动维度要压的东西。
#
# 幂等：每次整目录重建，内容完全由本函数决定，不读也不改仓库外的任何东西。
build_fixture_repo() {
  rm -rf "$BENCH_REPO"
  mkdir -p "$BENCH_REPO"

  # --- Rust ---
  write_file "$BENCH_REPO/src/main.rs" <<'EOF'
//! 夹具入口：够小，用来验证「小文件 Tab」的恢复路径。
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first() {
        Some(path) => println!("open {path}"),
        None => println!("usage: fixture [repo]"),
    }
}
EOF

  write_file "$BENCH_REPO/src/lib.rs" <<'EOF'
//! 夹具库：只导出两个纯函数，保证 Tab 打开时能走完整的解码 + 高亮路径。
pub fn add(left: i64, right: i64) -> i64 {
    left + right
}

pub fn clamp_line(line: usize, max: usize) -> usize {
    if line == 0 {
        return 1;
    }
    line.min(max.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_works() {
        assert_eq!(add(1, 2), 3);
    }
}
EOF

  write_file "$BENCH_REPO/src/editor/buffer.rs" <<'EOF'
//! 夹具：模拟编辑器缓冲区，含中文注释（顺带覆盖 UTF-8 的语法高亮路径）。
pub struct Buffer {
    pub text: String,
    pub cursor_line: usize,
    pub dirty: bool,
}

impl Buffer {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cursor_line: 1,
            dirty: false,
        }
    }

    /// 光标下移到下一行；到文件末尾就停在最后一行，不越界。
    pub fn move_down(&mut self) {
        let lines = self.text.lines().count().max(1);
        if self.cursor_line < lines {
            self.cursor_line += 1;
        }
    }

    /// 写入内容并标记为未保存。
    pub fn insert(&mut self, extra: &str) {
        self.text.push_str(extra);
        self.dirty = true;
    }

    pub fn line_count(&self) -> usize {
        self.text.lines().count()
    }
}
EOF

  write_grammar_table "$BENCH_REPO/$BIG_DIFF_REL_PATH" "base"

  # --- TypeScript ---
  write_file "$BENCH_REPO/web/src/app.ts" <<'EOF'
// 夹具：前端入口，负责把 Diff 视图挂到容器上。
import { renderDiffView } from "./components/DiffView";
import { fetchDiff } from "./api/client";

export async function boot(root: HTMLElement): Promise<void> {
  const diff = await fetchDiff("HEAD");
  renderDiffView(root, diff);
}

void boot(document.getElementById("app") as HTMLElement);
EOF

  write_file "$BENCH_REPO/web/src/components/DiffView.tsx" <<'EOF'
// 夹具：虚拟化 Diff 视图的最小形状（只保留行高与滚动相关的字段）。
import { useMemo, useRef } from "react";

export interface DiffLine {
  kind: "ctx" | "add" | "del";
  text: string;
}

export function renderDiffView(root: HTMLElement, lines: DiffLine[]): void {
  root.textContent = lines.map((l) => `${l.kind}\t${l.text}`).join("\n");
}

export function useVisibleRows(lines: DiffLine[], scrollTop: number, rowHeight: number) {
  const lastScroll = useRef(0);
  return useMemo(() => {
    lastScroll.current = scrollTop;
    const first = Math.floor(scrollTop / rowHeight);
    const count = Math.ceil(600 / rowHeight) + 2;
    return lines.slice(first, first + count);
  }, [lines, scrollTop, rowHeight]);
}
EOF

  write_file "$BENCH_REPO/web/src/api/client.ts" <<'EOF'
// 夹具：只做形状，不发网络请求（压测环境 Docker-free / 无网络）。
export interface DiffPayload {
  path: string;
  unified: string;
}

export async function fetchDiff(rev: string): Promise<DiffPayload[]> {
  return [{ path: "src/generated/grammar_table.rs", unified: rev }];
}

export function toCrlf(text: string): string {
  return text.replace(/\n/g, "\r\n");
}
EOF

  # --- JSON ---
  write_file "$BENCH_REPO/package.json" <<'EOF'
{
  "name": "flint-bench-fixture",
  "private": true,
  "version": "0.0.0",
  "type": "module",
  "scripts": {
    "build": "tsc --noEmit",
    "test": "echo fixture"
  },
  "dependencies": {
    "react": "^19.0.0"
  }
}
EOF

  write_file "$BENCH_REPO/tsconfig.json" <<'EOF'
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "jsx": "react-jsx",
    "strict": true,
    "noEmit": true
  },
  "include": ["web/src/**/*.ts", "web/src/**/*.tsx"]
}
EOF

  # --- TOML ---
  # 空 [workspace] 表：夹具是独立仓库，别让误入的人被 cargo 的
  # 「believes it's in a workspace when it's not」拦住。
  write_file "$BENCH_REPO/Cargo.toml" <<'EOF'
[package]
name = "flint-bench-fixture"
version = "0.0.0"
edition = "2021"

[dependencies]

[workspace]
EOF

  # 全部走 git_bench（显式隔离 gitconfig）：既不读用户全局 gitconfig
  # （有人开了 commit.gpgsign / hooksPath / init.defaultBranch），
  # 也绝不往真实 $HOME 写任何东西。
  (
    git_bench init -q "$BENCH_REPO" || exit 1
    # 用 symbolic-ref 而不是 `git init -b`：后者要 git ≥ 2.28，这里不押版本。
    git_bench -C "$BENCH_REPO" symbolic-ref HEAD refs/heads/main || exit 1
    git_bench -C "$BENCH_REPO" config user.name "FlintEdit Bench" || exit 1
    git_bench -C "$BENCH_REPO" config user.email "bench@localhost.invalid" || exit 1
    git_bench -C "$BENCH_REPO" config commit.gpgsign false || exit 1
    git_bench -C "$BENCH_REPO" add -A || exit 1
    git_bench -C "$BENCH_REPO" commit -q -m "bench: fixture base" || exit 1
  ) || die "夹具仓库初始化失败（git 不可用或写入 $BENCH_REPO 失败）"

  # base 提交完再把大文件改成 modified 变体 → worktree 里留下 ≥5,000 行 Diff。
  write_grammar_table "$BENCH_REPO/$BIG_DIFF_REL_PATH" "modified"
}

# 自检：夹具必须真的长成规格要求的样子，否则后面所有内存/滚动数字都无意义。
# 这里刻意用 exit 失败而不是 `n/a` —— 夹具造错属于脚本 bug，不该被当成测量缺失。
verify_fixture_repo() {
  local tracked diff_lines tabs_count
  tracked=$(git_bench -C "$BENCH_REPO" ls-files | wc -l | tr -d ' ')
  if [[ "$tracked" != "${#FIXTURE_TAB_PATHS[@]}" ]]; then
    die "夹具应有 ${#FIXTURE_TAB_PATHS[@]} 个受版本控制的文件，实际 $tracked 个"
  fi

  # 每个 Tab 都必须真实存在：restore_session 会静默丢弃指向不存在文件的 Tab，
  # 夹具一旦少一个文件就会变成「9 Tab 压测」，而脚本自己毫无察觉。
  local p
  local missing=""
  for p in "${FIXTURE_TAB_PATHS[@]}"; do
    if [[ ! -f "$BENCH_REPO/$p" ]]; then
      missing="$missing $p"
    fi
  done
  if [[ -n "$missing" ]]; then
    die "夹具缺少文件：$missing"
  fi

  # 行数用 git 自己的 numstat 实测，不按“我写了 5200 行”推算。
  diff_lines=$(git_bench -C "$BENCH_REPO" -c color.ui=false diff --numstat -- "$BIG_DIFF_REL_PATH" \
    | awk '{print $1 + $2}')
  if [[ -z "$diff_lines" ]]; then
    diff_lines=0
  fi
  if (( diff_lines < 5000 )); then
    die "大 Diff 只有 $diff_lines 行变更，达不到「≥5,000 行」的要求（夹具生成逻辑被改坏？）"
  fi
  BIG_DIFF_ACTUAL_LINES="$diff_lines"

  tabs_count=${#FIXTURE_TAB_PATHS[@]}
  printf '夹具自检：tracked_files=%s tabs=%s big_diff_changed_lines=%s\n' \
    "$tracked" "$tabs_count" "$BIG_DIFF_ACTUAL_LINES"
}

# 应用级数据目录 = $HOME/Library/Application Support/FlintEdit（见
# crates/flint-app/src/ui_kit/mod.rs 的 app_data_dir）。压测把 HOME 指到
# target/bench-home，于是会话、窗口几何、草稿全部落在 target/ 里，
# 真实 ~/Library/Application Support/FlintEdit 一个字节都不会被动到。
isolated_app_data_dir() {
  # 必须与 ui_kit::app_data_dir() 同口径：macOS 走 Library/Application Support，
  # Linux 走 XDG（$HOME/.local/share/flintedit；启动时另行 unset XDG_DATA_HOME，
  # 保证隔离 HOME 决定落点）。口径不一致则会话播种静默失效、10 Tab 不恢复。
  if [[ "$(uname -s)" == "Darwin" ]]; then
    printf '%s/Library/Application Support/FlintEdit' "$BENCH_HOME"
  else
    printf '%s/.local/share/flintedit' "$BENCH_HOME"
  fi
}

bench_session_dir() {
  local repo_key="$1"
  printf '%s/sessions/%s' "$(isolated_app_data_dir)" "$(session_dir_name "$repo_key")"
}

# 把 10 Tab 会话快照播种到隔离 HOME。
#
# 每轮启动前都会调用一次：应用退出时会 flush_session 改写 state.json，
# 不重播就会让第 2/3 轮的初始条件与第 1 轮不同，冷/热数字便不可比。
seed_session_snapshot() {
  local dir state i n lines cursor path
  dir=$(bench_session_dir "$BENCH_REPO_CANON")
  state="$dir/state.json"
  mkdir -p "$dir"

  n=${#FIXTURE_TAB_PATHS[@]}
  {
    printf '{\n  "tabs": [\n'
    i=0
    while (( i < n )); do
      path="${FIXTURE_TAB_PATHS[$i]}"
      # 光标放在文件中段：比 (1,1) 更容易暴露“恢复后跳到行首”那类回归。
      lines=$(wc -l < "$BENCH_REPO/$path" | tr -d ' ')
      cursor=$(( (lines + 1) / 2 ))
      if (( cursor < 1 )); then
        cursor=1
      fi
      printf '    {\n      "path": "%s",\n      "cursor_line": %d,\n      "cursor_col": 1,\n      "scroll_top": 0.0,\n      "is_dirty": false\n    }' \
        "$path" "$cursor"
      if (( i < n - 1 )); then
        printf ',\n'
      else
        printf '\n'
      fi
      i=$(( i + 1 ))
    done
    printf '  ],\n  "active_index": %d,\n  "commit_draft": ""\n}\n' "$FIXTURE_ACTIVE_INDEX"
  } > "$state"

  printf '%s' "$state"
}

# 用 python3 校验刚播种的 state.json（schema 与 Rust 侧 Serialize 的形状一致）：
# 10 个 Tab、active_index 是合法下标、每个 Tab 五个字段齐全。
check_state_json() {
  local state="$1"
  python3 - "$state" <<'PY'
import json
import sys

path = sys.argv[1]
with open(path, "r", encoding="utf-8") as fh:
    data = json.load(fh)

tabs = data["tabs"]
active = data.get("active_index")
assert isinstance(tabs, list) and len(tabs) == 10, f"tabs={len(tabs)} 期望 10"
assert isinstance(active, int) and 0 <= active < len(tabs), f"active_index 非法: {active!r}"
keys = {"path", "cursor_line", "cursor_col", "scroll_top", "is_dirty"}
for idx, tab in enumerate(tabs):
    missing = keys - set(tab)
    assert not missing, f"tabs[{idx}] 缺字段 {sorted(missing)}"
print(f"state_json_ok tabs={len(tabs)} active_index={active}")
PY
}

# 编排夹具：造仓 → 自检 → 算会话键 → 播种快照 → 校验 → 打印全部路径。
# 打印的 `KEY=VALUE` 是给人和 CI 一起看的：`--fixture-only` 的验收就是靠它。
prepare_fixture() {
  log "准备 10 Tab 稳态夹具（target/ 内，隔离 HOME）"
  mkdir -p "$BENCH_LOGS"

  build_fixture_repo
  verify_fixture_repo

  # 会话键以 `git rev-parse --show-toplevel` 的输出为准 —— 应用侧
  # RepoStore::open 就是拿这条命令的 stdout 当 root_key 去读写会话的，
  # 不是 std::fs::canonicalize。macOS 上两者通常一致，但一旦不一致
  # （符号链接、/var vs /private/var），只有跟 git 同口径才能命中同一个目录。
  local git_top real_top
  git_top=$(git_bench -C "$BENCH_REPO" rev-parse --show-toplevel 2>/dev/null || true)
  real_top=$(canonicalize_path "$BENCH_REPO")
  if [[ -n "$git_top" ]]; then
    BENCH_REPO_CANON="$git_top"
    if [[ "$git_top" != "$real_top" ]]; then
      printf '注意：git toplevel=%s 与 realpath=%s 不一致，会话目录名以 git 的值为准\n' \
        "$git_top" "$real_top"
    fi
  else
    BENCH_REPO_CANON="$real_top"
  fi

  rm -rf "$BENCH_HOME"
  mkdir -p "$BENCH_HOME"

  local state session_dir
  state=$(seed_session_snapshot)
  session_dir=$(bench_session_dir "$BENCH_REPO_CANON")
  check_state_json "$state"

  printf 'BENCH_REPO=%s\n' "$BENCH_REPO"
  printf 'BENCH_REPO_CANONICAL=%s\n' "$BENCH_REPO_CANON"
  printf 'BENCH_HOME=%s\n' "$BENCH_HOME"
  printf 'BENCH_APP_DATA_DIR=%s\n' "$(isolated_app_data_dir)"
  printf 'BENCH_SESSION_DIR=%s\n' "$session_dir"
  printf 'BENCH_STATE_JSON=%s\n' "$state"
  printf 'BENCH_TABS=%d\n' "${#FIXTURE_TAB_PATHS[@]}"
  printf 'BENCH_ACTIVE_INDEX=%d\n' "$FIXTURE_ACTIVE_INDEX"
  printf 'BENCH_BIG_DIFF_FILE=%s\n' "$BENCH_REPO/$BIG_DIFF_REL_PATH"
  printf 'BENCH_BIG_DIFF_CHANGED_LINES=%s\n' "$BIG_DIFF_ACTUAL_LINES"
  return 0
}

# ---------------------------------------------------------------------------
# §3.3 需求 2：冷/热启动双口径采集
# ---------------------------------------------------------------------------

# 读取进程的物理内存占用（MB）。macOS 用 footprint 的 phys_footprint；
# Linux 用 /proc/<pid>/smaps_rollup 的 Pss（共享页按比例分摊，是
# phys_footprint 最接近的对应口径；RSS 把共享页整份计入，只作兜底）。
# 两个口径不可直接互比，回填 BENCHMARKS 时必须标注平台。
phys_footprint_mb() {
  local pid="$1"
  if [[ "$(uname -s)" != "Darwin" ]]; then
    local pss_kb
    pss_kb=$(awk '/^Pss:/ {print $2}' "/proc/$pid/smaps_rollup" 2>/dev/null || true)
    case "$pss_kb" in
      ''|*[!0-9]*)
        pss_kb=$(awk '/^VmRSS:/ {print $2}' "/proc/$pid/status" 2>/dev/null || true)
        ;;
    esac
    case "$pss_kb" in
      ''|*[!0-9]*) echo "n/a" ;;
      *) echo "$(( pss_kb / 1024 ))" ;;
    esac
    return
  fi
  # `footprint` 在 macOS 上可用；无权限时返回空。
  local raw
  raw=$(footprint -p "$pid" 2>/dev/null | grep -i 'phys_footprint' | head -1 || true)
  if [[ -z "$raw" ]]; then
    echo "n/a"
    return
  fi
  # 形如：phys_footprint: 32 MB  或  phys_footprint: 33,554,432 B
  if [[ "$raw" =~ ([0-9]+)\ MB ]]; then
    echo "${BASH_REMATCH[1]}"
  elif [[ "$raw" =~ ([0-9,]+)\ B ]]; then
    local bytes="${BASH_REMATCH[1]//,/}"
    echo "$(( bytes / 1024 / 1024 ))"
  else
    echo "n/a"
  fi
}

# 从 stderr 日志里取某个埋点阶段的毫秒数（取第一次出现）；取不到就输出空串。
#
# 应用内埋点格式（crates/flint-app/src/main.rs，由 FLINT_STARTUP_TRACE=1 开启）：
#   [startup] first_render_done        123 ms
# 阶段名可用：main_enter / app_constructed / prefetch_done / app_run_enter /
#             ui_kit_init_done / keys_done / prefetch_joined /
#             window_open_requested / window_closure_enter / workbench_new_done /
#             attach_repo_done / restore_tabs_done / window_opened /
#             first_render_done / menus_done / initial_status_ready
parse_trace_stage() {
  local logfile="$1" stage="$2"
  if [[ ! -f "$logfile" ]]; then
    return 0
  fi
  awk -v want="$stage" '$1 == "[startup]" && $2 == want { print $3; exit }' "$logfile"
}

# 同 parse_trace_stage，但把缺失写成 `n/a`。
# **绝不拿外部 osascript 数字回填这里** —— 两者口径不同（一个含 AppleScript
# 解释器启动开销，一个不含），混用就等于伪造实测值。
trace_stage_ms() {
  local logfile="$1" stage="$2" ms
  ms=$(parse_trace_stage "$logfile" "$stage")
  case "$ms" in
    ''|*[!0-9]*) printf 'n/a'; return 0 ;;
  esac
  printf '%s' "$ms"
}

# 打印一轮日志里的全部 [startup] 行（用于定位 625ms 到底花在哪一段）。
print_trace_breakdown() {
  local logfile="$1" line found=0
  if [[ -f "$logfile" ]]; then
    while IFS= read -r line; do
      case "$line" in
        "[startup]"*) printf '  %s\n' "$line"; found=1 ;;
      esac
    done < "$logfile"
  fi
  if (( found == 0 )); then
    printf '  n/a（该产物未输出 [startup] 行：StartupTrace 尚未合入此构建，或未以 FLINT_STARTUP_TRACE=1 启动）\n'
  fi
}

# 启动一次，同时记录两个口径：
#   ROUND_EXTERN_MS —— 外部 osascript「窗口出现」耗时（保守上界）
#   ROUND_TRACE_MS  —— 应用内 `first_render_done`（真实首帧，主门禁）
# bash 3.2 没有多返回值，结果写进上面两个全局变量。
#
# 额外环境变量参数（如 FLINT_EAGER_RESTORE=1）以 KEY=VALUE 形式跟在后面。
launch_and_wait_window() {
  local bin="$1" logfile="$2"
  shift 2
  local t0 t1 pid n out deadline
  local script

  ROUND_EXTERN_MS="n/a"
  ROUND_TRACE_MS="n/a"
  ROUND_PID=""

  : > "$logfile"
  t0=$(now_ms)
  # HOME 指到隔离目录：真实会话/几何/草稿绝不参与压测，也绝不被压测污染。
  env -u XDG_DATA_HOME HOME="$BENCH_HOME" FLINT_STARTUP_TRACE=1 "$@" "$bin" "$BENCH_REPO" \
    >/dev/null 2>"$logfile" &
  pid=$!

  # 注意 pid 必须是脚本自己的 `$!`：它是 env 的 exec 后的那个 pid，
  # 也就是应用进程本身，因此可以按 pid 精确问「这个进程有几个窗口」。
  script="tell application \"System Events\" to count windows of (first process whose unix id is $pid)"

  # 用 SECONDS（内置整数秒）做超时闸门，避免每轮询一次就 spawn 一个取时间的进程。
  deadline=$(( SECONDS + APPEAR_TIMEOUT_SECS ))
  while (( SECONDS < deadline )); do
    if ! kill -0 "$pid" 2>/dev/null; then
      # 进程已经退出（崩溃/仓库打不开），不必再空等到超时。
      break
    fi
    if command -v osascript >/dev/null 2>&1; then
      out=$(osascript -e "$script" 2>/dev/null || true)
    elif command -v xdotool >/dev/null 2>&1; then
      # Linux：按 pid 查 X11 窗口。GPUI 在 Xvfb/X11 下建窗后即可见；
      # Wayland 原生会话 xdotool 查不到，此时 extern 记 n/a、只看 trace。
      out=$(xdotool search --pid "$pid" 2>/dev/null | wc -l | tr -d ' ' || true)
    else
      out=""
    fi
    # **必须严格匹配纯整数**，不能 `tr -cd '0-9'`：osascript 失败时可能把
    # 错误文案里的数字（行号、AppleEvent 错误码 -1728 等）留在 stdout 上，
    # 剥出数字就会被当成「已有 N 个窗口」，冷启动数字随即变成假值。
    if [[ "$out" =~ ^[[:space:]]*([0-9]+)[[:space:]]*$ ]]; then
      n="${BASH_REMATCH[1]}"
      if (( n > 0 )); then
        t1=$(now_ms)
        ROUND_EXTERN_MS=$(( t1 - t0 ))
        break
      fi
    fi
    sleep 0.05
  done

  # 窗口检出可能早于首帧（Linux xdotool 在建窗瞬间即命中，first_render_done
  # 还没写进日志）：轮询等 trace 行出现再读，避免竞态把实测值读成 n/a。
  deadline=$(( SECONDS + APPEAR_TIMEOUT_SECS ))
  while (( SECONDS < deadline )); do
    if [[ -n "$(parse_trace_stage "$logfile" first_render_done)" ]]; then
      break
    fi
    if ! kill -0 "$pid" 2>/dev/null; then
      break
    fi
    sleep 0.05
  done

  ROUND_PID="$pid"
  ROUND_TRACE_MS=$(trace_stage_ms "$logfile" first_render_done)
}

# 收掉一个后端进程：先礼后兵，避免 GPUI 进程对 SIGTERM 迟钝时脚本挂住。
stop_app() {
  local pid="$1" i=0
  if [[ -z "$pid" ]]; then
    return 0
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    wait "$pid" 2>/dev/null || true
    return 0
  fi
  kill "$pid" 2>/dev/null || true
  while (( i < 20 )); do
    if ! kill -0 "$pid" 2>/dev/null; then
      break
    fi
    sleep 0.1
    i=$(( i + 1 ))
  done
  if kill -0 "$pid" 2>/dev/null; then
    kill -9 "$pid" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
}

# 3 轮冷/热启动 + 逐轮内存，最后给 warm-only 均值。
# cold（第 1 轮，构建后首次）单独一项，**不进均值**。
measure_startup_rounds() {
  local name="$1" bin="$2"
  local r kind round_log pid extern trace fp
  local warm_n=0 warm_sum=0 warm_trace_n=0 warm_trace_sum=0
  local cold_extern="n/a" cold_trace="n/a"

  log "$name 冷/热启动 ${BENCH_ROUNDS} 轮（round1=cold，其余=warm；cold 不进 warm 均值）"
  cat <<EOF
口径说明：
  extern_window_ms  = 外部 osascript 轮询「窗口出现」的耗时。含 AppleScript 解释器
                      启动开销与 50ms 轮询量化，是**保守上界**，不是首帧时间。
  first_render_ms   = 应用内 FLINT_STARTUP_TRACE=1 打印的 first_render_done，
                      即真实首帧，主门禁看这个；构建未含埋点时记 n/a。
  cold 只是「构建后首次启动」，没有 sudo purge 无法真正清空文件系统缓存，
  因此这个 cold 是**不取巧前提下能拿到的最冷值**，不宣称是纯冷启动。
EOF

  r=1
  while (( r <= BENCH_ROUNDS )); do
    if (( r == 1 )); then
      kind="cold"
    else
      kind="warm"
    fi
    round_log="$BENCH_LOGS/${name}-${kind}-${r}.log"

    # 每轮重播快照：保证轮次之间初始条件完全一致。
    seed_session_snapshot > /dev/null
    launch_and_wait_window "$bin" "$round_log"
    pid="$ROUND_PID"
    extern="$ROUND_EXTERN_MS"
    trace="$ROUND_TRACE_MS"

    fp="n/a"
    if (( BIN_ONLY == 0 )); then
      if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        sleep "$RENDER_SETTLE_SECS"
        fp=$(phys_footprint_mb "$pid")
      else
        printf '  注意：本轮进程已退出，phys_footprint 记 n/a\n'
      fi
    fi

    printf 'round=%d kind=%s extern_window_ms=%s first_render_ms=%s phys_footprint_MB=%s\n' \
      "$r" "$kind" "$extern" "$trace" "$fp"

    if [[ "$kind" == "cold" ]]; then
      cold_extern="$extern"
      cold_trace="$trace"
    else
      case "$extern" in
        ''|*[!0-9]*) ;;
        *) warm_n=$(( warm_n + 1 )); warm_sum=$(( warm_sum + extern )) ;;
      esac
      case "$trace" in
        ''|*[!0-9]*) ;;
        *) warm_trace_n=$(( warm_trace_n + 1 )); warm_trace_sum=$(( warm_trace_sum + trace )) ;;
      esac
    fi

    # 滚动采样只在最后一轮做一次：它本来就依赖人工滚动，重复三轮纯属浪费时间。
    if (( BIN_ONLY == 0 )) && (( r == BENCH_ROUNDS )); then
      if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        sample_scroll "$name" "$pid"
      else
        printf 'sample 输出: n/a（进程已退出）\nscroll_peak_phys_footprint_MB=n/a\n'
      fi
    fi

    stop_app "$pid"
    r=$(( r + 1 ))
  done

  printf 'cold_extern_window_ms=%s\n' "$cold_extern"
  printf 'cold_first_render_ms=%s\n' "$cold_trace"
  if (( warm_n > 0 )); then
    printf 'warm_avg_extern_window_ms=%d（%d 轮整数均值，分母不含 cold）\n' \
      "$(( warm_sum / warm_n ))" "$warm_n"
  else
    printf 'warm_avg_extern_window_ms=n/a（无有效 warm 样本）\n'
  fi
  if (( warm_trace_n > 0 )); then
    printf 'warm_avg_first_render_ms=%d（%d 轮整数均值，分母不含 cold）\n' \
      "$(( warm_trace_sum / warm_trace_n ))" "$warm_trace_n"
  else
    printf 'warm_avg_first_render_ms=n/a（构建未输出 first_render_done）\n'
  fi

  log "$name 启动阶段明细（第 1 轮 stderr）"
  print_trace_breakdown "$BENCH_LOGS/${name}-cold-1.log"
}

# 滚动采样：用 `sample` 抓 CPU，用 `footprint` 抓内存。
# 自动化只能拉起采样窗口，真正的连续滚动需要人或 UI 自动化注入，
# 因此这里如实标注「需人工滚动」——不滚动时采到的是空闲值。
sample_scroll() {
  local name="$1" pid="$2"
  local out="$BENCH_LOGS/sample-${name}.txt"
  log "$name 滚动采样（${SCROLL_SECS}s；需同时手动滚动大 Diff）"
  if ! command -v sample >/dev/null 2>&1; then
    printf 'sample 输出: n/a（sample 不可用）\n'
  else
    sample "$pid" "$SCROLL_SECS" -file "$out" >/dev/null 2>&1 || true
    if [[ -f "$out" ]]; then
      printf 'sample 输出: %s\n' "$out"
    else
      printf 'sample 输出: n/a（sample 未产出文件，通常是权限问题）\n'
    fi
  fi
  printf 'scroll_peak_phys_footprint_MB=%s\n' "$(phys_footprint_mb "$pid")"
}

# 10 Tab 稳态内存（§3.3 需求 3）。
#
# 用 FLINT_EAGER_RESTORE=1 关掉惰性恢复，得到与旧基线同口径的数字；
# 默认惰性恢复的数字在上面的 round 行里已经有了。两个口径分开报，不取平均。
measure_steady_state_10tab() {
  local name="$1" bin="$2"
  local logfile="$BENCH_LOGS/${name}-eager-steady.log"
  local pid fp="n/a"

  log "$name 10 Tab 稳态内存（FLINT_EAGER_RESTORE=1，${RENDER_SETTLE_SECS}s 后采样）"
  seed_session_snapshot > /dev/null
  launch_and_wait_window "$bin" "$logfile" FLINT_EAGER_RESTORE=1
  pid="$ROUND_PID"

  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    sleep "$RENDER_SETTLE_SECS"
    fp=$(phys_footprint_mb "$pid")
  fi

  printf 'steady_10tab_phys_footprint_MB=%s\n' "$fp"
  printf 'steady_10tab_tabs=%d\n' "${#FIXTURE_TAB_PATHS[@]}"
  cat <<'EOF'
  说明：这是 eager 恢复（全部 Tab 立即构造）口径，用来和旧基线比。
        若该后端尚未实现 FLINT_EAGER_RESTORE，本数字实际等于默认惰性口径，
        回填 docs/BENCHMARKS.md 时必须标注清楚，不可当成“旧行为”基线。
EOF

  stop_app "$pid"
}

# ---------------------------------------------------------------------------
# 一个后端：构建 → 体积 → 冷/热 3 轮 → 10 Tab 稳态 → 滚动
# ---------------------------------------------------------------------------

bench_backend() {
  local name="$1"
  shift
  local target_dir="$1"
  shift
  # 其余参数是额外的 cargo 参数（例如 --features gpui-fast）。

  log "构建 $name（target-dir=$target_dir）"
  cargo build -p flint-app --release --target-dir "$target_dir" "$@"
  local bin="$target_dir/release/flint"
  if [[ ! -x "$bin" ]]; then
    echo "构建产物缺失: $bin" >&2
    return 1
  fi

  log "$name 二进制体积"
  ls -lh "$bin"
  local size_bytes
  size_bytes=$(stat -f%z "$bin" 2>/dev/null || stat -c%s "$bin")
  echo "bytes=$size_bytes"

  measure_startup_rounds "$name" "$bin"

  if (( BIN_ONLY == 0 )); then
    measure_steady_state_10tab "$name" "$bin"
  fi
}

# ---------------------------------------------------------------------------
# 包体维度：arm64 .dmg
# ---------------------------------------------------------------------------

bench_dmg() {
  log "打包 arm64 .dmg"
  if ! command -v hdiutil >/dev/null 2>&1; then
    echo "n/a（hdiutil 不可用，非 macOS 环境）"
    return 0
  fi
  local backend local_bin stage dmg
  for backend in "$@"; do
    local_bin="$REPO_ROOT/target/$backend/release/flint"
    if [[ ! -x "$local_bin" ]]; then
      echo "$backend: 产物缺失，跳过"
      continue
    fi
    stage="$REPO_ROOT/target/dmg-staging-$backend"
    dmg="$REPO_ROOT/target/flint-$backend.dmg"
    rm -rf "$stage"
    mkdir -p "$stage"
    cp "$local_bin" "$stage/"
    rm -f "$dmg"
    hdiutil create -volname "FlintEdit" -srcfolder "$stage" -ov -format UDZO "$dmg" >/dev/null
    echo "$backend .dmg:"
    ls -lh "$dmg"
    local dmg_bytes
    dmg_bytes="$(stat -f %z "$dmg" 2>/dev/null || stat -c %s "$dmg")"
    printf '%s .dmg: %s bytes\n' "$backend" "$dmg_bytes"
    if (( dmg_bytes <= DMG_MAX_BYTES )); then
      printf '%s .dmg 门禁：通过（≤ 11 MiB）\n' "$backend"
    else
      printf '%s .dmg 门禁：未通过（> 11 MiB）\n' "$backend"
    fi
  done
}

# ---------------------------------------------------------------------------
# 包体维度：Linux .tar.xz（Phase 1，--linux）
# ---------------------------------------------------------------------------
#
# Linux 门禁 .tar.xz ≤ 11 MiB（2026-12-12 按平台重定，RFC-001 附录 H）；
# 与 .dmg 压缩方式不同，数字不互相回填。调用 scripts/package_linux.sh 走真实
# 打包路径（构建 + 桌面入口 + install.sh），再对产物称重。
bench_linux_package() {
  log "打包 Linux .tar.xz"
  if [[ ! -x "$REPO_ROOT/scripts/package_linux.sh" ]]; then
    echo "n/a（scripts/package_linux.sh 缺失）"
    return 0
  fi
  # 图标缺失时打包脚本会明确报错；这里不让它打断整轮压测，记 n/a。
  if ! "$REPO_ROOT/scripts/package_linux.sh" --skip-appimage; then
    echo "n/a（打包失败，原因见上；常见于 assets/icons/128x128.png 未补）"
    return 0
  fi
  local tarball
  tarball="$(ls -t "$REPO_ROOT"/release-assets/FlintEdit-*-linux-*.tar.xz 2>/dev/null | head -1 || true)"
  if [[ -z "$tarball" ]]; then
    echo "n/a（未找到 .tar.xz 产物）"
    return 0
  fi
  local bytes
  bytes="$(stat -c %s "$tarball" 2>/dev/null || stat -f %z "$tarball")"
  local mb_int=$(( bytes / 1024 / 1024 ))
  printf 'Linux .tar.xz: %s (%s bytes, 约 %s MiB)\n' "$tarball" "$bytes" "$mb_int"
  if (( bytes <= TAR_XZ_MAX_BYTES )); then
    printf 'Linux .tar.xz 门禁：通过（≤ 11 MiB）\n'
  else
    printf 'Linux .tar.xz 门禁：未通过（> 11 MiB）\n'
  fi
}

# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------

main() {
  log "参数与磁盘守卫"
  # 先校验可调环境变量。不校验的话，`BENCH_ROUNDS=3x` 会在跑到第 3 轮时
  # 才被 set -e 打断，那时已经白等了好几轮 sleep 和两次 cargo build。
  require_uint "RENDER_SETTLE_SECS" "$RENDER_SETTLE_SECS"
  require_uint "SCROLL_SECS" "$SCROLL_SECS"
  require_uint "BENCH_ROUNDS" "$BENCH_ROUNDS"
  require_uint "APPEAR_TIMEOUT_SECS" "$APPEAR_TIMEOUT_SECS"
  if (( BENCH_ROUNDS < 1 )); then
    die "BENCH_ROUNDS 必须 ≥ 1（当前 $BENCH_ROUNDS）。正式基线必须是 3 轮。"
  fi

  printf 'REPO_ROOT=%s\n' "$REPO_ROOT"
  printf 'DO_DMG=%d BIN_ONLY=%d FIXTURE_ONLY=%d DO_LINUX=%d\n' "$DO_DMG" "$BIN_ONLY" "$FIXTURE_ONLY" "$DO_LINUX"
  printf 'RENDER_SETTLE_SECS=%s SCROLL_SECS=%s BENCH_ROUNDS=%s APPEAR_TIMEOUT_SECS=%s\n' \
    "$RENDER_SETTLE_SECS" "$SCROLL_SECS" "$BENCH_ROUNDS" "$APPEAR_TIMEOUT_SECS"

  # 守卫必须在任何构建/写盘之前，这是 §3.3 需求 1 的全部意义。
  # 受检目录用 target/（真正的写盘目标），不是 `.`：两者完全可能不在同一个卷上。
  if (( FIXTURE_ONLY == 1 )); then
    disk_guard "$BENCH_MIN_FREE_KB_FIXTURE" "仅夹具" "$REPO_ROOT/target"
  else
    disk_guard "$BENCH_MIN_FREE_KB_FULL" "全量压测" "$REPO_ROOT/target"
  fi

  prepare_fixture

  if (( FIXTURE_ONLY == 1 )); then
    log "完成（--fixture-only：未构建、未启动应用）"
    cat <<'NOTE'
夹具已就绪。上面 BENCH_STATE_JSON / BENCH_SESSION_DIR / BENCH_REPO 三行就是
接下来手工复现 10 Tab 稳态时需要的全部路径。例如：

  HOME="$PWD/target/bench-home" FLINT_STARTUP_TRACE=1 FLINT_EAGER_RESTORE=1 \
    ./target/release/flint "$PWD/target/bench-repo"

注意：应用以 $HOME/Library/Application Support/FlintEdit 作数据目录；
HOME 一旦指错，就恢复不到这 10 个 Tab（本脚本用隔离 HOME 正是为了不碰真实目录）。
NOTE
    return 0
  fi

  log "环境"
  if command -v rustc >/dev/null 2>&1; then
    rustc --version
  else
    echo "rustc: n/a（不可用）"
  fi
  if command -v cargo >/dev/null 2>&1; then
    cargo --version
  else
    echo "cargo: n/a（不可用）"
  fi
  sw_vers 2>/dev/null || uname -a
  uname -m
  df -h . 2>/dev/null || true

  if (( DO_LINUX == 1 )); then
    # Linux 门禁只测默认后端 gpui-pre（默认后端已锁定，见 BENCHMARKS 第七节；
    # gpui-fast A/B 是 macOS 维度）。target-dir 用默认 target/，与
    # package_linux.sh 共用同一份 release 产物，避免整棵依赖树重编两遍。
    bench_backend "gpui-pre" "$REPO_ROOT/target"
  else
    bench_backend "gpui-pre" "$REPO_ROOT/target/pre"
    bench_backend "gpui-fast" "$REPO_ROOT/target/fast" --features gpui-fast
  fi

  if (( DO_DMG == 1 )); then
    bench_dmg pre fast
  fi

  if (( DO_LINUX == 1 )); then
    bench_linux_package
  fi

  log "完成"
  cat <<'NOTE'
提示（哪些数字本脚本给不了，别把 n/a 当 0）：
- cold 只是「构建后首次」，没有 sudo purge 就拿不到真正的纯冷启动；
  first_render_ms 才是主门禁口径，extern_window_ms 只是保守上界。
- first_render_ms=n/a 表示该构建没有打印 [startup] 行（埋点未合入或
  未以 FLINT_STARTUP_TRACE=1 启动），此时不允许用 extern 数字顶替。
- 滚动维度的 CPU/峰值内存必须人工在窗口里连续滚动大 Diff，
  脚本只负责在采样窗口内抓取；不滚动时采到的是空闲值。
- 10 Tab 稳态内存的 eager/lazy 两个口径分别报，不取平均、不互相回填。
- 中文 IME 无法自动化，必须人工在 Input / Textarea / Editor 三处各打一遍
  （RFC-003 §3.4 的 IME-1..4）。
NOTE
}

# 测试钩子：只加载函数不执行主流程，用于纯函数（如 session_dir_name）单测。
# 正常调用永远不要设置它。
if [[ "${BENCH_SOURCE_ONLY:-0}" != "1" ]]; then
  main "$@"
fi
