#!/usr/bin/env bash
#
# 构建 spike/freerdp_c 下的所有 C 冒烟程序
#
# 对应 STEPS.md：
#   S1-5  link_check    —— 静态库能链接、无缺失符号、settings 生命周期可用
#   S1-6  rdp_capture   —— 连接真实 Windows 主机并抓取首帧，输出 PNG
#
# 用法：
#   ./build.sh            构建全部
#   ./build.sh link_check 只构建指定的那个
#
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$DIR/../.." && pwd)"
PREFIX="$ROOT/vendor/dist/freerdp-macos-$(uname -m)"

ALL_TARGETS=(link_check rdp_capture)
TARGETS=("${@:-}")
if [[ -z "${TARGETS[0]:-}" ]]; then
  TARGETS=("${ALL_TARGETS[@]}")
fi

if [[ ! -d "$PREFIX/lib" ]]; then
  echo "未找到 FreeRDP 构建产物：$PREFIX"
  echo "请先执行 scripts/build-freerdp.sh"
  exit 1
fi

export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:$(brew --prefix openssl@3)/lib/pkgconfig:$(brew --prefix)/lib/pkgconfig"

# FreeRDP 3.32 的 winpr/sspi.h 带 deprecated 标记，屏蔽噪音
WARN_FLAGS="-Wno-deprecated-declarations"

# macOS 系统框架：winpr 依赖这些
FRAMEWORKS=(
  -framework CoreFoundation
  -framework Security
  -framework SystemConfiguration
  -framework CoreServices
  -framework IOKit
  -framework Foundation
)

for target in "${TARGETS[@]}"; do
  src="$DIR/$target.c"
  out="$DIR/$target"

  if [[ ! -f "$src" ]]; then
    echo "跳过 $target：找不到 $src"
    continue
  fi

  echo "[spike] 编译 $target"
  # shellcheck disable=SC2086
  cc -std=c11 -O2 $WARN_FLAGS \
    $(pkg-config --cflags freerdp3 freerdp-client3) \
    "$src" -o "$out" \
    $(pkg-config --libs --static freerdp3 freerdp-client3) \
    "${FRAMEWORKS[@]}"
  echo "[spike] 完成 $out"
done
