# 光标解码：真机取证记录

> 这份记录留着，是因为光标解码连着栽了两次跟头，两次的**错误诊断**都比 bug 本身更值得记。

## 症状与最终根因

用户报告：「光标变成了黑色的颠倒的，并且不变化」。

实际是**两个独立缺陷叠在一起**，看起来像一件事：

| 缺陷 | 表现 | 根因 |
| --- | --- | --- |
| 光标变黑 | 箭头从彩色变纯黑 | 把 `PointerCacheSize` / `ColorPointerCacheSize` 报成 0，服务端随即从 32bpp 彩色光标**退化成 1bpp 单色**（1bpp 只有黑白两色） |
| 边缘发硬 | 光标轮廓有锯齿、白边 | 32bpp 的 AND 位被一律当成透明，抗锯齿边缘像素被清零 |

「颠倒」和「不变化」是这两个变化的**视觉叠加**：1bpp 不翻转、32bpp 翻转，
两种位深走不同分支，看着就像解码整体坏了。

## 取证方法（关键）

前两次诊断都栽在**没有真实数据**上：

1. 第一次猜「指针缓存只带下标拿不到位图」→ 查日志发现是通道丢弃
2. 第二次猜「行序假设错了」→ 验证方法本身是**循环论证**：
   自己按「自下而上」假设造数据，再拿去和 FreeRDP 的输出比——
   两边犯同一个错，所以永远一致，什么也证明不了

**正确做法**：连真机把服务端下发的原始 XOR/AND 掩码落盘，
再用 FreeRDP 自己的 `freerdp_image_copy_from_pointer_data` 解同一份数据，
输出即权威答案。测试夹具就是这么来的：

```
raw-41x39-32bpp-xor6396-and234.bin      ← 服务端原始掩码（真机抓）
raw-41x39-32bpp-xor6396-and234.bin.and
REAL32_REF_BGRA                          ← FreeRDP 解同一份数据的结果
```

有了它，两件事一次说清：

- **行序**：32bpp 掩码确实是自下而上（FreeRDP `vFlip = (xorBpp != 1)`），
  翻转必须保留。真机 41×39 数据上，翻转比不翻转少 258 个像素差异。
- **对齐**：行长补 **2 字节**（不是 4）。真机 32×32 的 xor 长度 3072
  = 4×32×24，正好等于 `stride × height`，一验就知道。

### 复现抓取

```sh
# 临时钩子（已移除，夹具已入库）：在 decode() 里按 DAISY_CURSOR_RAW 落盘原始掩码
DAISY_CURSOR_RAW=/tmp/raw DAISY_CURSOR_OUT=/tmp/cur \
DAISY_RDP_PASSWORD='<密码>' \
  cargo run -p daisy-rdp --example input_probe 192.0.2.20 /tmp/cur/probe none

# 用 FreeRDP 解同一份数据拿权威输出
cc -O0 verify.c -o /tmp/verify \
   -Ivendor/dist/freerdp-macos-arm64/include/freerdp3 \
   -Ivendor/dist/freerdp-macos-arm64/include/winpr3 \
   -Lvendor/dist/freerdp-macos-arm64/lib -lfreerdp3 -lwinpr3
/tmp/verify /tmp/raw/raw-41x39-32bpp-xor6396-and234.bin 41 39 32 > ref.bgra
```

## 32bpp 的 AND 位规则（最容易写错的一处）

`AND=1` **不等于**「这个像素全透明」。

- **1bpp / 24bpp**：没有 alpha 通道，AND 位是唯一的透明度来源 → 一律透明
- **32bpp**：掩码**自带 alpha**，AND 位标的是「本该透明但边缘做了抗锯齿」。
  一律清零会让光标轮廓变硬露出锯齿。真机那41×39 缩放光标上有 **32 个**
  这样的边缘像素，alpha 在 31~127 之间。

正确做法（与 FreeRDP 一致）：AND=1 时**只把 RGB 抹成 0，保留掩码自带的 alpha**。
纯黑（RGB 全 0）才真正转透明——那是「镂空」的约定。

改这一处后，与 FreeRDP 权威输出**逐字节完全一致**（0 差异）。

## 教训

1. **验证方法要先于结论**。造数据去比对，只能证明「我和我一致」。
   要证明「我对了」，基准必须来自**独立的真实来源**。
2. **一个症状可能是多个缺陷叠加**。「黑+ 颠倒 + 不变化」听起来像一件事，
   实际是「位深从 32bpp 退化成 1bpp」这一个根因带出的两个观感。
3. **改协议参数要先想副作用**。把缓存容量报 0 看起来只是「让服务端别偷懒」，
   实际会改变服务端选择的光标格式。
4. **断言要选对数据**。FreeRDP 自带的 9×16 箭头上下对称，翻不翻转结果一样，
   拿它验方向等于没验；24×24 的 I-beam 与真机 41×39 箭头才分得清。

## 现状

- `crates/daisy-rdp/src/cursor.rs` 有4 条真机数据测试，
  覆盖 1bpp 与 32bpp，各自与 FreeRDP 权威输出逐字节比对
- 改动 `mask_row` 让 1bpp 也翻转，`real_server_cursor_matches_freerdp_byte_for_byte`
  立刻红（274 像素差异）——证明这些测试真的能抓到方向错误
---

## 工字形光标完全不显示：`AND=1` 有**四**档，我只实现了三档

用户报：「光标移到编辑区域的工字形光标显示不出来」。

### 根因

1bpp 的 AND/XOR 双掩码各有1 位，合起来是**四种**组合
（MS-RDPBCGR "Drawing Monochrome Pointers"，FreeRDP `color.c:602-609` 按四档处理）：

| AND | XOR | 含义 | 之前的实现 |
| --- | --- | --- | --- |
| 0 | 0 | 黑 | ✓ |
| 0 | 1 | 白 | ✓ |
| 1 | 0 | 透明 | ✓ |
| 1 | 1 | **反色**（`(x+y)&1` 黑白棋盘） | **✗ 被当成透明** |

**漏掉第四档的后果是「消失」而不是「变形」。** 真机抓的 32×32 工字形，
1024 个像素里998 个是「透明」、**26 个是「反色」**，一个黑白都没有——
把 `AND=1` 一律当透明，那 26 个像素就被清成全透明，光标**彻底看不见**。

反色棋盘的用意正是让光标在任意背景色上都看得出来（纯黑光标落在黑背景上就消失了）。

### 取证：新增 `cursor_sweep` 探针

之前的探针只能读「最新一张」光标，抓不到特定形状。这次新增
`crates/daisy-rdp/examples/cursor_sweep.rs`：`Win+R` 起记事本，
让指针依次停在桌面/标题栏/四边/文本区/任务栏，每遇到一种新形状就报尺寸。

```sh
DAISY_RDP_PASSWORD='<密码>' \
  cargo run -p daisy-rdp --example cursor_sweep 192.0.2.20
```

### 顺带发现：24bpp 也有同样的第四档

FreeRDP 对 24bpp 是两档（非黑即反色）。之前把 24bpp 的 `AND=1` 一律当透明，
24bpp 的工字形同样会消失。一并修好。

### 实现上的一个坑

1bpp 与彩色路径现在**共用** `apply_and_bit`，但要注意**判据是颜色不是位深**：
1bpp 里 `XOR=1` 显白 → 走「白→反色」；`XOR=0` 显黑 → 走「黑→透明」。
第一次重构时我把黑色硬传进去，工字形又消失了——传进去的必须是该像素本来的颜色。

另外 32bpp 的判据是**整个 32 位 ARGB**（FreeRDP 比 `0xFF000000` / `0xFFFFFFFF`），
不是只看 RGB：半透明的抗锯齿边缘像素必须原样放行。

### 护栏

3 条真机数据测试（1bpp 工字形 + 32bpp 彩色 + 32bpp I-beam），
全部与 FreeRDP 权威输出逐字节比对。特意验过：把 `AND=1` 退回「一律透明」，
`real_server_ibeam_is_not_invisible` 立刻红并报「实际只有 0 个可见像素」。
