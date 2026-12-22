#!/usr/bin/env bash
#
# 验证 RDP 的地址支持：域名 / IPv4 / IPv6。
#
# 需求背景：RDP 与 SSH 都要支持 IP 地址、域名，以及 IPv6。
#
# 分两层验证，因为它们是两件不同的事：
#
#   1. 地址层 —— 解析得到的地址对不对、TCP 有没有建立。
#      用一个本地假监听器（不是 RDP 服务）就能证明：
#      连进来了就说明该种写法被正确解析并连上了。
#   2. 协议层 —— 连真 RDP 服务器能不能出画面。
#      对 IPv4 用 192.0.2.20:3389 实测；IPv6 需要一台有 IPv6 的
#      RDP 服务器，当前没有，留作 S8/S11 的验收项。
#
# 用法：
#   spike/rdp_addr_probe.sh                 只跑地址层
#   spike/rdp_addr_probe.sh --with-real     额外跑一次真实 Windows 主机
#
# 前置：先 `spike/freerdp_c/build.sh rdp_capture` 编好程序。

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CAPTURE="./spike/freerdp_c/rdp_capture"
PROBE_PORT=13389
LOG=/tmp/daisy-rdp-addr.log
RUN_REAL=0

for arg in "$@"; do
  case "$arg" in
    --with-real) RUN_REAL=1 ;;
    *) echo "未知参数：$arg"; exit 2 ;;
  esac
done

if [[ ! -x "$CAPTURE" ]]; then
  echo "缺少 $CAPTURE，请先跑 spike/freerdp_c/build.sh rdp_capture" >&2
  exit 2
fi

# S1 踩过的坑：FreeRDP 会读代理环境变量，本机 ClashX 会把流量劫走
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY

pass=0
fail=0

# probe <用例名> <host 参数> <监听模式> <期望地址族>
probe() {
  local name="$1" host="$2" mode="$3" expect="$4"

  rm -f "$LOG"
  python3 spike/rdp_addr_listener.py --port "$PROBE_PORT" --log "$LOG" --only "$mode" --accepts 1 &
  local listener_pid=$!
  sleep 0.4

  DAISY_RDP_PASSWORD='probe-not-used' "$CAPTURE" "$host" "$PROBE_PORT" probe 800 600 /tmp/daisy-probe.png \
    >/dev/null 2>&1

  # 监听器最多等 10 秒
  wait "$listener_pid" 2>/dev/null

  local got
  got=$(grep -o 'family=[a-z0-9]*' "$LOG" 2>/dev/null | head -1 | cut -d= -f2)
  if [[ -z "$got" ]]; then
    got="none"
  fi

  if [[ "$got" == "$expect" ]]; then
    printf '  \033[32m✓\033[0m %-46s host=%-24s 落到 %s\n' "$name" "$host" "$got"
    pass=$((pass + 1))
  else
    printf '  \033[31m✗\033[0m %-46s host=%-24s 期望 %s，实际 %s\n' \
      "$name" "$host" "$expect" "$got"
    fail=$((fail + 1))
  fi
}

echo "== 地址层：解析与 TCP 建立 =="
echo "   （监听器只做 TCP，不实现 RDP 协议；连进来即证明地址层可用）"
echo

probe "IPv4 字面量"                 "127.0.0.1"  both v4
probe "IPv6 裸字面量"               "::1"        both v6
probe "IPv6 带方括号"               "[::1]"      v6   none   # 见下方说明
probe "域名（IPv6/IPv4 双栈都听）"  "localhost"  both v6
probe "域名回退到 IPv4"             "localhost"  v4   v4

echo
echo "== 协议层：连真实 RDP 服务器 =="
if [[ "$RUN_REAL" == "1" ]]; then
  echo "   目标 192.0.2.20:3389（IPv4）"
  if DAISY_RDP_PASSWORD="${DAISY_RDP_PASSWORD:-}" \
     "$CAPTURE" 192.0.2.20 3389 Administrator 1024 768 /tmp/daisy-real.png \
     >/dev/null 2>&1 && [[ -s /tmp/daisy-real.png ]]; then
    printf '  \033[32m✓\033[0m %-46s 出图 %s 字节\n' "真实主机 IPv4" "$(stat -f%z /tmp/daisy-real.png)"
    pass=$((pass + 1))
  else
    printf '  \033[31m✗\033[0m %-46s 未出图\n' "真实主机 IPv4"
    fail=$((fail + 1))
  fi
  echo "   目标 ::1 —— 本机没有 RDP 服务，跳过"
else
  echo "   （加 --with-real 可实测 192.0.2.20）"
  echo "   IPv6 的真实 RDP 服务器当前没有，留作 S8/S11 验收项"
fi

echo
echo "通过 $pass 项，失败 $fail 项"
[[ "$fail" == "0" ]]
