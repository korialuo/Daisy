#!/usr/bin/env python3
"""地址探测监听器：记录谁连进来了、来自哪个地址族。

配合 spike/rdp_addr_probe.sh 使用。
FreeRDP 的地址解析用 getaddrinfo(AF_UNSPEC) 并逐个尝试，
因此「连进来了」就足以证明该种地址写法被正确解析并建立了 TCP。
"""

import argparse
import selectors
import socket
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--log", required=True, help="观测结果写入的文件")
    parser.add_argument("--accepts", type=int, default=1, help="接受几个连接后收工")
    parser.add_argument(
        "--only",
        choices=["both", "v4", "v6"],
        default="both",
        help="只监听某一种地址族（用来验证回退行为）",
    )
    args = parser.parse_args()

    selector = selectors.DefaultSelector()
    listeners = []

    if args.only in ("both", "v4"):
        v4 = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        v4.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        v4.bind(("127.0.0.1", args.port))
        v4.listen(8)
        selector.register(v4, selectors.EVENT_READ, "v4")
        listeners.append(v4)

    if args.only in ("both", "v6"):
        v6 = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
        v6.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        v6.bind(("::1", args.port))
        v6.listen(8)
        selector.register(v6, selectors.EVENT_READ, "v6")
        listeners.append(v6)

    with open(args.log, "w", encoding="utf-8") as log:
        print(f"listening port={args.port} mode={args.only}", file=log, flush=True)

        accepted = 0
        while accepted < args.accepts:
            for key, _ in selector.select(timeout=10.0):
                conn, peer = key.fileobj.accept()
                family = "v6" if ":" in peer[0] else "v4"
                line = f"accepted family={family} peer={peer[0]}:{peer[1]}"
                print(line, file=log, flush=True)
                accepted += 1
                # 回一个非 RDP 的字节流，让 FreeRDP 在协议阶段失败——
                # 我们只关心 TCP 是否建立
                try:
                    conn.sendall(b"not-a-rdp-server\r\n")
                finally:
                    conn.close()
                if accepted >= args.accepts:
                    break
            else:
                print("timeout waiting for connection", file=log, flush=True)
                break

    for listener in listeners:
        listener.close()

    return 0


if __name__ == "__main__":
    sys.exit(main())
