#!/usr/bin/env bash
#
# 在 macOS 上构建 FreeRDP 静态库（供 Daisy 以库模式集成）
#
# 设计取舍：
#   - 只构建库，不构建 xfreerdp / SDL 客户端可执行文件（Daisy 自己管窗口和渲染）
#   - 关闭 FFmpeg / SWScale / Cairo / CUPS / PCSC / GSSAPI，减少第三方依赖
#   - 关闭 X11 / Wayland，macOS 用不到
#   - 静态库（BUILD_SHARED_LIBS=OFF），便于 Rust 侧链接，避免 dylib 路径问题
#
# 用法：
#   scripts/build-freerdp.sh                    # 配置 + 构建 + 安装
#   CONFIGURE_ONLY=1 scripts/build-freerdp.sh   # 只配置，快速验证选项
#   CLEAN=1 scripts/build-freerdp.sh            # 先清空构建目录再重来
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
SRC="$ROOT/vendor/freerdp"
BUILD="$ROOT/vendor/build/freerdp-macos-$ARCH"
PREFIX="$ROOT/vendor/dist/freerdp-macos-$ARCH"

OPENSSL_PREFIX="$(brew --prefix openssl@3)"

log() { printf '\n[build-freerdp] %s\n' "$*"; }

if [[ ! -f "$SRC/CMakeLists.txt" ]]; then
  log "未找到 FreeRDP 源码，请先执行 scripts/fetch-freerdp.sh"
  exit 1
fi

if [[ "${CLEAN:-0}" == "1" ]]; then
  log "清空构建目录 $BUILD"
  rm -rf "$BUILD"
fi

# 本机 which openssl 指向 conda 的 3.5.7，必须显式把 brew 的 openssl@3 顶到最前
export PKG_CONFIG_PATH="$OPENSSL_PREFIX/lib/pkgconfig"
export CMAKE_PREFIX_PATH="$OPENSSL_PREFIX"

# Opus 音频编解码，默认关闭。
# 原因有二：
#   1. Daisy v1 范围只要求复制粘贴 / 远控 / 分辨率自适应，不含 RDP 音频；
#   2. Homebrew 的 opus.pc 输出 -I.../include/opus，而 FreeRDP 源码写的是
#      #include <opus/opus.h>，需要的是父目录，两者不兼容，直接开会导致编译失败。
# 需要音频时用 WITH_OPUS=ON 运行本脚本，下面的 EXTRA_CMAKE_ARGS 会补上父目录。
WITH_OPUS="${WITH_OPUS:-OFF}"

# Apple clang 在 x86_64 上不提供 `__cpu_model`。winpr 的 sysinfo.c 用
# `__builtin_cpu_supports()` 探测 SSE3/AVX 等特性，展开后要求链接期有这个符号，
# 而 Rust 的链接命令行不带编译器运行时库（libclang_rt），于是在 Intel 机器上
# 直接 undefined symbol。arm64 上这段代码在 `#if defined(__x86_64__)` 之外，
# 所以只有 Intel 暴露。
# 处理：x86_64 时把这些探测定义成 0，FreeRDP 走 SSE2 基线路径——功能不受影响，
# 只是不启用 AVX/AVX2 优化。
#
# 必须用 `-include` 注入头文件，不能直接写 `-D__builtin_cpu_supports(x)=0`：
# 函数式宏带括号，Ninja 把 CFLAGS 原样拼进命令行又交给 `/bin/sh`，括号会被当成
# shell 语法（`syntax error near unexpected token '('`），连 CMake 的编译器探测
# 都过不去。`-include <路径>` 里没有括号，安全。
CFLAGS_EXTRA=""
if [[ "$ARCH" == "x86_64" ]]; then
  CPU_COMPAT_H="$BUILD/cpu-compat.h"
  mkdir -p "$BUILD"
  printf '#define __builtin_cpu_supports(x) 0\n' > "$CPU_COMPAT_H"
  CFLAGS_EXTRA="-include $CPU_COMPAT_H"
  log "x86_64：用 $CPU_COMPAT_H 屏蔽 __builtin_cpu_supports（Apple clang 缺 __cpu_model）"
fi
if [[ "$WITH_OPUS" == "ON" ]]; then
  CFLAGS_EXTRA="$CFLAGS_EXTRA -I$(brew --prefix opus)/include"
  log "Opus 已启用，注入额外 include 路径"
fi

log "配置：源码=$SRC"
log "配置：构建=$BUILD"
log "配置：安装=$PREFIX"
log "配置：OpenSSL=$OPENSSL_PREFIX"

# `WITH_VERBOSE_WINPR_ASSERT=OFF`：预研阶段这个 runtime-check 默认开着，实连时
# FreeRDP 自己会警告「might slow down the application」，画面刷新率受牵连（PLAN R18）。
# 它只影响断言宏，不改任何结构体布局，绑定无需重新生成。
#
# `WITH_JSON_DISABLED=ON`：不加这个开关，FreeRDP 的 JsonDetect 会做一次「尽力而为」
# 的探测——Intel 机器上 Homebrew 前缀是 `/usr/local`，正好在 CMake 默认搜索路径里，
# 会意外吃进系统 json-c，编出调用 `_json_object_*` 的 winpr；而 Apple Silicon 的
# `/opt/homebrew` 不在默认路径，探测失败后退回自带的 json-stub.c。结果同一份源码
# 在两个架构上产出的静态库行为不同：Intel 那份还要求额外链接 libjson-c，Rust 侧
# 没链，链接期就是一堆 undefined symbol。
# 强关之后两端都用 stub，产物一致，也不会让 dmg 依赖 `/usr/local/lib/libjson-c.dylib`。
# Daisy 用不到 winpr 的 JSON（那是 .rdp 文件解析 / RDG 网关用的），画面、键鼠、
# 剪贴板、分辨率都不经过它。
cmake -S "$SRC" -B "$BUILD" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_C_FLAGS="$CFLAGS_EXTRA" \
  -DWITH_VERBOSE_WINPR_ASSERT=OFF \
  -DWITH_JSON_DISABLED=ON \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0 \
  -DBUILD_SHARED_LIBS=OFF \
  -DFREERDP_UNIFIED_BUILD=ON \
  -DWITH_CLIENT_COMMON=ON \
  -DWITH_CLIENT=OFF \
  -DWITH_SERVER=OFF \
  -DWITH_CHANNELS=ON \
  -DWITH_CLIENT_CHANNELS=ON \
  -DCHANNEL_URBDRC=OFF \
  -DWITH_SAMPLE=OFF \
  -DWITH_MANPAGES=OFF \
  -DWITH_FFMPEG=OFF \
  -DWITH_SWSCALE=OFF \
  -DWITH_CAIRO=OFF \
  -DWITH_CUPS=OFF \
  -DWITH_PCSC=OFF \
  -DWITH_GSSAPI=OFF \
  -DWITH_X11=OFF \
  -DWITH_WAYLAND=OFF \
  -DWITH_MACAUDIO=OFF \
  -DWITH_OPENSSL=ON \
  -DWITH_MBEDTLS=OFF \
  -DWITH_LIBRESSL=OFF \
  -DWITH_OPUS="$WITH_OPUS" \
  -DBUILD_TESTING=OFF \
  -DWITH_CCACHE=OFF \
  -DWITH_CLANG_FORMAT=OFF \
  2>&1 | tail -60

if [[ "${CONFIGURE_ONLY:-0}" == "1" ]]; then
  log "仅配置模式，结束"
  exit 0
fi

log "构建"
cmake --build "$BUILD" --parallel

log "安装到 $PREFIX"
cmake --install "$BUILD"

log "完成"
log "头文件：$(find "$PREFIX/include" -name '*.h' 2>/dev/null | wc -l | tr -d ' ') 个"
log "静态库："
find "$PREFIX/lib" -maxdepth 1 -name '*.a' -exec ls -lh {} \; 2>/dev/null | awk '{print "  " $9 "  " $5}'
