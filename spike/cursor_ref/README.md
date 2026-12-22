# 光标解码交叉核对

拿 **FreeRDP 自己的解码函数** 跑同一份光标位图数据，输出结果供
`crates/daisy-rdp/src/cursor.rs` 的 `matches_freerdp_reference_output` 比对。

## 为什么需要它

光标方向这类 bug 特别难自证。位图的**形状**和**颜色**全对，只是上下颠倒，
截图上看也就是"箭头指错方向"，很容易被误判成坐标换算错、热点算错，
或者干脆归咎于服务端发错了数据。有了 C 侧真实输出当基准，
"我们解出来的像素" 和 "FreeRDP 解出来的像素" 就能逐字节对齐。

第一次踩的坑正是这个：RDP 的两类指针掩码**行序方向相反**——
1bpp 的 AND/XOR 双掩码自上而下，16/24/32bpp 的彩色掩码**自下而上**
（`vendor/freerdp/libfreerdp/codec/color.c` 里写死成 `vFlip = (xorBpp != 1)`）。
按同一种方向读所有位深，彩色光标画出来就是颠倒的。

## 编译运行

```sh
D=vendor/dist/freerdp-macos-arm64
cc -O0 -g spike/cursor_ref/main.c -o /tmp/cursor_ref \
   -I$D/include/freerdp3 -I$D/include/winpr3 \
   -L$D/lib -lfreerdp3 -lwinpr3
/tmp/cursor_ref
```

头文件路径里的 `include/winpr3` 不能少——`codec/color.h` 会 `#include <winpr/crt.h>`。

## 三个用例

| 用例 | 位深 | 尺寸 | 覆盖的坑 |
| --- | --- | --- | --- |
| `case32` | 32 | 2×2 | 彩色掩码自下而上 |
| `case24` | 24 | 3×2 | 奇数宽度 → 行尾补 **2** 字节（不是 4）+ 自下而上 |
| `case1` | 1 | 2×2 | 单色掩码自上而下，**不能**跟着翻转 |

## 参考输出

```
=== case32
ff0000ff ff0000ff          ← 上行红
0000ffff 0000ffff          ← 下行蓝
=== case24
ff0000ff ff0000ff ff0000ff ← 上行红
00ff00ff 00ff00ff 00ff00ff ← 下行绿
=== case1
ffffffff ffffffff          ← 上行白白
000000ff ffffffff          ← 下行黑白
```

改动 `cursor.rs` 的解码逻辑后，先跑这个程序确认期望值有没有变，
再改 Rust 测试里的断言——顺序反了就把错误固化进去了。