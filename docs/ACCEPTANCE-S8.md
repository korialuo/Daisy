# S8 验收记录 · RDP

> 分阶段记录 RDP 的真机验收结果。目标机 `192.0.2.20`（Windows Server，Administrator）。
> 密码只从环境变量传，不进命令行、不写入本文档。
>
> **还没验的部分统一记在 [`PENDING-TESTS.md`](PENDING-TESTS.md)**（含命令、判定标准、
> 失败排查），本文档只记「已经验过并留下证据」的内容。
>
> 本文是**按时间追加**的验收流水，越往后越新；当前的整体状态以 [README](../README.md)
> 的功能表为准。文中引用的部分截图（`rdp-*.png`）在早期整理时没有随仓库保存，
> 判定以表格里的日志摘录与命令输出为准。

---

## 2026-10-13 · 步骤 61（Rust 侧首次真机出图）

### 命令

```bash
DAISY_RDP_PASSWORD='<密码>' DAISY_RDP_SETTLE_MS=8000 \
  cargo run -q -p daisy-rdp --example capture 192.0.2.20 /tmp/rdp_frame.png
```

### 结果

```
目标 192.0.2.20 分辨率 1024x768，稳定期 8000 ms
连接成功，等待画面稳定 ...
拿到第 67 帧：1024x768 stride=4096（3145728 字节）
已写出 /tmp/rdp_frame.png
```

画面内容：Windows Server「服务器管理器·仪表板」，颜色正常（无红蓝通道颠倒）。

### 结论

**Rust 侧 FreeRDP 封装首次在真实 Windows 主机上跑通全链路**：

| 环节 | 结果 |
| --- | --- |
| TCP 连接 3389 | ✅ |
| TLS 握手 | ✅（自签名证书，当前跳过校验——见 PLAN.md R17） |
| NLA 认证 | ✅ |
| PostConnect / GDI 初始化 | ✅ |
| `EndPaint` 帧回调跨 FFI 边界 | ✅ 收到 67 帧 |
| 整屏帧拷贝 + 帧序号递增 | ✅ |
| 帧 → PNG 写出、画面正确 | ✅ |

`stride = 4096 = 1024 × 4`，本机恰好无行尾填充；带填充的情形由
`render::to_rgba` 的单测覆盖（stride=13 用例）。

### 本轮抓到并修复的缺陷

**`PIXEL_FORMAT_XRGB32` 手写常量错误（0x00000000）**

- 现象：认证通过后立刻失败，报 `ERRCONNECT_POST_CONNECT_FAILED [0x00020003]`，
  日志里 `gdi_init_ex: failed to initialize gdi`、
  `Local framebuffer format UNKNOWN`。
- 根因：FreeRDP 里 `PIXEL_FORMAT_XRGB32` 是**宏**
  （`FREERDP_PIXEL_FORMAT(32, TYPE_ARGB, 0, 8, 8, 8)`），bindgen 导不出宏，
  我们在 Rust 侧手写成了 `0x00000000`——恰好等于 `PIXEL_FORMAT_NONE`，
  于是 `gdi_init` 认为"没有目标格式"而拒绝初始化。
- 为什么没早点发现：失败表象（连不上）与凭据失效高度相似，
  长期被"密码过期"掩盖；C 版预研程序用的是宏（值正确），所以从未暴露。
- 修复：按头文件定义复刻 `freerdp_pixel_format(...)` 计算（得 `0x2001_0888`），
  并加单测 `pixel_format_matches_the_header` 钉住数值。

**教训**：手写 FFI 常量必须对着头文件逐个算，不能凭印象或"看着像"。
宏类常量尤其危险——编译期不会报错，运行期才以毫不相干的表象炸出来。

### 尚未验证（后续步骤）

- 步骤 62 键鼠输入注入
- 步骤 63 剪贴板双向
- 步骤 64 / 64b 分辨率动态调整 / 画面缩放
- 步骤 64d IPv6 协议层
- 步骤 65 错误处理（含证书警告：当前 R17 的无条件跳过要改成首连确认）

---

## 2026-10-13 · 步骤 61 界面接线（画面显示在 Daisy 窗口内）

### 做法

新增两个模块：

| 模块 | 职责 |
| --- | --- |
| `daisy-app/src/rdp_session.rs` | 专用线程持有 `RdpClient`，UI 线程经通道收发 |
| `daisy-app/src/views/rdp_view.rs` | 帧 → 纹理上传、状态展示、等比缩放居中绘制 |

标签页内容抽象成 `TabContent`（终端 / RDP）——RDP 画面是位图，没有配色与字号，
`apply_appearance` 只作用于终端。

### 两条设计约束（与 FreeRDP 打交道时不能绕开）

1. **`RdpClient` 不是 `Send`**（持有 FreeRDP 上下文的裸指针），且 FreeRDP 要求连接与
   事件泵在同一线程。所以线程由 `RdpSession` 创建、`RdpClient` 一生不离开它；
   跨线程只传**像素数据**与**状态文案**。
2. **帧与状态用不同通道**：帧是「最新覆盖」语义（容量 1，满了丢弃——否则 1080p 一帧
   8 MB 能在一秒内吃掉几百 MB），状态一条都不能丢（无界通道）。

### 一个真机才暴露的坑：断开后鼠标「卡住」

第一版把冻结画面也走 `draw_cursor`，结果远端主动断开后鼠标僵在黑屏左下角
（断开那一刻的位置）不动，只有把指针移出整个窗口才恢复。

原因是两件事叠在一起：
1. 远端光标是按 `last_pointer` 画的，断开之后再也没人更新这个坐标；
2. 画完远端光标会 `set_cursor_icon(None)` 藏起本机光标。

于是屏幕上只剩一个不会动的假指针。修法很简单：`paint_frame(ui, false)` 时
**不画远端光标**（`draw_cursor` 与 `input` 一起放进 `interactive` 分支）。
回归测试 `frozen_frame_keeps_the_local_cursor_visible` 伪造「有画面 + 有远端光标 +
指针停在画面里」那一刻，断言这一帧的 `cursor_icon` 不是 `None`——先复现再修的。

### 验证

```bash
DAISY_DATA_DIR=/tmp/daisy-rdp-demo \
DAISY_SMOKE_AUTOCONNECT="Windows 测试机" cargo run -p daisy-app
```

结果：标签页出现「Windows 测试机」，中央区域渲染出完整的 Windows Server
「服务器管理器」界面，颜色正常、按可用区域等比缩放居中；状态栏显示「会话 2 个」
（本地终端 + RDP 各一个）。

### 尚未验证（后续步骤）

- 键鼠输入（步骤 62）——画面可见但还不能操作
- 剪贴板（63）、分辨率动态调整（64）、画面缩放四档（64b）、IPv6 协议层（64d）
- 错误处理与证书警告（65）：当前 RDP 只支持直连，经代理/跳板机需要 FreeRDP 侧支持；
  证书仍是无条件跳过（PLAN.md R17）

---

## 2026-10-13 · 步骤 62 键鼠输入注入

### 做法

| 模块 | 职责 |
| --- | --- |
| `daisy-rdp/src/input.rs`（新） | 扫描码表、扩展位、指针 / 滚轮标志、`InputEvent`。**不依赖 GUI**，协议常量可单测 |
| `daisy-rdp/src/freerdp.rs` | `RdpClient::send_input`：`context->input` → `freerdp_input_send_keyboard_event_ex` / `..._mouse_event` |
| `daisy-app/src/rdp_session.rs` | 输入与断开共用一条指令队列（保证断开排在它之前的输入之后处理） |
| `daisy-app/src/views/rdp_view.rs` | 事件捕获、`egui::Key` → 扫描码、**鼠标坐标反变换**、滚轮攒格 |
| `daisy-rdp/examples/input_probe.rs`（新） | 真机注入探针，注入前后各抓一帧比对 |

### 三处值得记下的实现要点

1. **键盘用 `..._event_ex(down, repeat, rdp_scancode)`**，而不是自己拼 `KBD_FLAGS_*`——
   标志位组装交给 FreeRDP，我们只负责「哪个键 + 按下/抬起/重复」。扫描码用
   `code | KBDEXT(0x0100)` 表示扩展键。
2. **键位表用宏生成**，枚举与扫描码写在同一行，不存在「加了变体忘了填码」的中间状态。
   手写常量的风险已有前例：`PIXEL_FORMAT_XRGB32` 那次被写错成 `PIXEL_FORMAT_NONE`。
3. **鼠标按键要记「远端还按着哪个键」**。按下落在画面内、抬起可能已经在画面外
   （甚至拖到别的控件上），只按坐标过滤会漏掉抬起事件，远端就永远处于按住状态。
   所以：按下的前提是在画面内，**抬起无条件转发**。

### 验证

**库层 + 协议层（`input_probe`，真实 Windows Server `192.0.2.20`）**

```bash
DAISY_RDP_PASSWORD='<密码>' cargo run -p daisy-rdp --example input_probe 192.0.2.20 /tmp/probe keys
```

- `keys`：`Win+R` → 远端弹出「运行」对话框（且带着上次的 `services.msc` 历史）。
  这一张图同时证明**扩展键位（Win = `0x5B | 0x100`）+ 普通字母 + 按下/抬起顺序**都对。
- `keys+click:266,686`：先 `Win+R` 再点 (266,686) → 对话框**关闭**。该坐标正是
  「取消」按钮的中心，命中说明**坐标换算精确到像素**、左键按下/抬起都生效。

**应用层（Daisy 自己的输入通道）**

```bash
DAISY_DATA_DIR=/tmp/daisy-rdp-demo DAISY_SMOKE_AUTOCONNECT="Windows 测试机" \
  DAISY_SMOKE_RDP_KEY=win+r cargo run -p daisy-app
```

截图显示「运行」对话框出现在 **Daisy 窗口内**的 RDP 画面里——证明
`视图 → RdpSession 通道 → RDP 线程 → RdpClient::send_input → FreeRDP → 远端` 整条链路通。
（`DAISY_SMOKE_RDP_KEY` 是新增的无人值守钩子；合成系统级键鼠事件需要辅助功能权限，
被系统拦下，所以只能从应用内部注入。）

顺带发现并修掉一个**注入时序**问题：连上 0.15 秒就发 `Win+R`，远端毫无反应——
那一刻远端还在切换会话。钩子改为**首帧之后等 3 秒**再注入。

### 尚未验证（需要人工）

- **egui 是否真的把按键/指针事件交给了 RDP 视图**：需要点击画面取得键盘焦点，
  而 AppleScript 点击与合成 HID 事件都被 macOS 权限拦下，无法脚本化。
  点击取焦、`EventFilter` 锁住 Tab/方向键/Esc 这些逻辑因此只有代码层面与单测保证。
- 滚轮（编码有单测，未在真机比对画面）、侧键（`Extra1/2` 未映射）、
  CapsLock / NumLock / PrintScreen / 菜单键（egui 没有对应变体，发不出去）。

---

## 2026-10-14 · Windows 光标（步骤 62 的补齐）

### 问题

用户反馈：鼠标移到远程桌面区域，一直是 macOS 的光标样式，看不到 Windows 的光标。

### 根因：RDP 不保证把光标合成进画面

实测两条：

1. 把指针移到新位置后，**服务端一帧新画面都不发**（探针 `move:x,y` 前后两帧逐字节相同）；
2. 画面里也找不到任何光标。

RDP 把光标形状当作**独立的更新消息**下发（`Pointer Color / Large / New / Cached Update`），
绘制是客户端的事。FreeRDP 3.x 把原始数据交给客户端（`rdp_update.pointer` 的六个回调），
`xfreerdp` 有窗口可画，我们没有——所以要自己接。

### 做法

| 层 | 内容 |
| --- | --- |
| `daisy-rdp/src/cursor.rs`（新） | 位图解码：1bpp AND/XOR 双掩码 + 16/24/32bpp。9 个单测 |
| `daisy-rdp/src/freerdp.rs` | PostConnect 里装六个光标回调；解码后缓存，`latest_cursor()` 取 |
| `daisy-app/src/rdp_session.rs` | 光标通道（容量 1，与帧同「最新覆盖」语义） |
| `daisy-app/src/views/rdp_view.rs` | 光标纹理（NEAREST，保持锐利）+ `cursor_rect` 定位 + 隐藏本机光标 |

### 三个关键点

1. **两张掩码的行对齐基准不同**：XOR 按 `xorBpp` 算，AND 永远 1bpp。混用会把每行读偏。
2. **位置只用本地指针的**：`gdi.cursor_x/y` 看着像服务端坐标，实测**发完移动事件也不更新**
   （一直是 (0,0)）。等它回报会慢一个来回，拿它兜底则会把光标画到左上角——两条都试过。
3. **隐藏本机光标是有条件的**：拿不到远端位图前不能藏，否则画面上什么指针都没有。
   拿到之后必须藏，两个箭头叠在一起会让人以为点不准。

### 验证（真实 Windows Server 192.0.2.20）

- 探针把收到的位图落盘转 PNG 肉眼确认：**标准 Windows 箭头 + 蓝色忙碌圈**，
  带抗锯齿 → 说明服务端发的是 32bpp 大光标，1bpp 路径也留了单测覆盖
- 应用内：注入 `move:640,330` 后截图，光标就画在该处（放大 4 倍可见箭头 + 蓝环）

### 已知限制（已解决两项）

- ~~**光标形状缓存拿不到**~~ → **已解决**：自己维护「服务端缓存下标 → 位图」的映射，
  并恢复 `PointerCacheSize` 默认值让服务端尽量发全图。注意**不能**把它报成 0——
  实测会让服务端把32bpp 彩色光标降级成 1bpp 单色（光标变黑）。
- ~~**光标形状切换会丢**~~ → **已解决**：形状改走覆盖式槽 `CursorSlot`
  （`Mutex<Option<..>>`）而非容量 1 的通道。形状是**状态**不是流，丢一次
  「缩放 → 箭头」的切换界面就会永远停在错的光标上。
- **光标不按帧重传**：形状没变就不重传（靠序号判断），位置每帧按本地坐标重算。
  这是有意为之：位图重传没有收益，位置本地算反而更精确。
- **解码踩过的坑见** [CURSOR-EVIDENCE.md](CURSOR-EVIDENCE.md)：掩码行序
  （彩色自下而上、1bpp 自上而下）、行长补 2 字节、`AND=1` 的三档 vs 四档
  （漏掉「反色」会让工字形光标彻底消失）。

---

## 2026-10-20 · 步骤 63 剪贴板双向：mac → Windows 粘贴终于打通

### 根因（一句话）

**我们把服务端的能力集原样回声了。** 服务端报 `generalFlags = 0x3E`
（含 `CB_CAN_LOCK_CLIPDATA`、文件流、巨型文件），我们一个字不改地回过去，
等于宣告「这些机制我都实现了」。服务端据此**放弃 `CB_FORMAT_DATA_REQUEST`**，
改用 `CB_LOCK_CLIPDATA` 跟我们交互；而锁按规范（§1.3.2.2.2）只是
「请保留文件流数据」的通知，**取数请求从此再也不来**——Windows 剪贴板一直为空，
所以右键粘贴是灰的、Ctrl+V 粘出空白。

更糟的是我们曾把锁当成取数信号去回 `FormatDataResponse`（第二十五轮）：
那条响应没有对应请求，服务端无从知道它属于哪个格式，直接丢弃，
**而且从此永久停止广播剪贴板变化**。同一天的两份日志正好对照：

| 版本 | 服务端广播剪贴板变化 |
| --- | --- |
| 10-15（忽略锁） | 29 次 |
| 10-16 起（用数据回锁） | 0 次 |

### 四组真机对照（192.0.2.20 + FreeRDP 协议日志）

| 实验 | 结果 |
| --- | --- |
| 回锁 / 关 2 秒重播 / 补临时目录 PDU | 全部无效，服务端 0 条取数请求 |
| **能力集只宣告 `CB_USE_LONG_FORMAT_NAMES`** | **服务端不再发锁，按规范来取数** ✅ |

修后报文：

```
→ ClientFormatList (26 字节, 标准格式 name 传 NULL)
← CB_FORMAT_LIST_RESPONSE (OK)          ← 没有锁
← CB_FORMAT_DATA_REQUEST                ← 服务端来取数
→ ClientFormatDataResponse (50 字节)    ← 数据送达
```

### 改动

1. 能力集固定为最小集（版本 2，只宣告长格式名），对齐 FreeRDP `client/mac/Clipboard.m`
2. 收到 `CB_LOCK_CLIPDATA` 只记日志——不回数据、不解锁
3. 标准格式的 `formatName` 传 NULL（规范允许；「必须带 CF_UNICODETEXT」是没证据的旧推断）
4. 服务端回 OK 后不再每 2 秒重播格式列表
5. 正向自检判据换成「收到 `CB_FORMAT_DATA_REQUEST`」——服务端装完自己的剪贴板
   不会回播给发起方，等广播永远空等

### 修饰键：Cmd+V 与 Ctrl+V 是两条不同的路

egui-winit 0.36.2 的 `is_paste_command` 只认 `modifiers.command && Key::V`，
命中后 `push(Event::Paste)` 并 **`return`**——不产出 `Event::Key`。所以：

| 按键 | egui 产出 | 处理入口 | 真机结果 |
| --- | --- | --- | --- |
| Cmd+V | `Event::Paste(text)` | Paste 分支 | ✅ 10-20 12:34 |
| Ctrl+V（mac） | `Event::Key{V}` | 按键兜底 | ✅ 10-20 12:25 三次 |

两条路互不相通，任一条挂掉那种修饰键就废。加固：抽出 `is_paste_shortcut()`
（`command || ctrl`，逻辑键与物理键同时认）、同帧已有 `Event::Paste` 就跳过兜底
（一次按键只粘一次）、兜底改读事件自带的 `modifiers`。

### 收尾

- FreeRDP 协议日志改为 `DAISY_FREERDP_LOG=1` 才开，默认不落盘
  （判据 `daisy_rdp::freerdp::protocol_log_enabled`，单测覆盖各种写法）
- 每键两条的 `[输入] 收到按键` 从 INFO 降到 DEBUG（打字时的刷屏源）
- 注入 Ctrl+V 之后若物理 Ctrl 仍按着，补发一次 `Ctrl↓`——
  注入序列末尾的 `Ctrl↑` 会把远端修饰键抬起，不补则紧接着的 Ctrl+Z 变成裸 z
- 探针删掉名存实亡的 `unused_watch` 分支

### 验证

- 真机报文：上报(26B) → OK → `CB_FORMAT_DATA_REQUEST` → 应答(30B/50B)
- GUI 实测：Cmd+V 与 Ctrl+V 均成功，服务端 40~60ms 内取数
- 516 个测试通过，clippy 零警告

---

## 2026-11-05 · 步骤 64 动态分辨率：库模式下把 disp 接起来

### 为什么 disp 比 cliprdr 麻烦（一句话）

cliprdr 是**静态通道**，拿到入口函数指针一装就完；disp 是 **DVC 插件**，
必须挂在 `drdynvc` 之下，由它按**名字**查插件表。而库模式（不走
`freerdp_client_context_new`）有两处没人替我们做：

| 缺什么 | 官方在哪做 | 不做会怎样 |
| --- | --- | --- |
| `freerdp_register_addin_provider` | `client/common/client.c:240` | 名字查找退化成 `dlopen` 找 `.so`，静态链接下**必然失败且毫无报错** |
| 加载 `drdynvc` 静态通道 | `freerdp_client_load_addins` step 5 | disp 插件永远没机会注册 |

### 踩到的链接坑

直接拿 `freerdp_channels_load_static_addin_entry` 当 provider 会炸在链接阶段：
它引用的 `CLIENT_STATIC_ADDIN_TABLE`（构建时生成）把**每个**已编译通道的 `.o`
都拖进链接，其中 remdesk 依赖三个没人提供的辅助符号：

```
"_remdesk_prepare_ctl_header", referenced from: _remdesk_virtual_channel_client_thread
"_remdesk_read_channel_header", ...
"_remdesk_write_ctl_header", ...
```

正解是**自己当 provider**，只回答 `disp` + `FREERDP_ADDIN_CHANNEL_DYNAMIC(0x2000)`，
其余返回 NULL——这样只拉进 disp 的 `.o`。

### 两处结构上的占用

1. `channels->drdynvc->OnChannelConnected` **已被 core 占用**
   （`client.c:555` 设为 `freerdp_drdynvc_on_channel_connected`，内部转 PubSub 事件）。
   要拿 disp 接口只能**链式覆盖**：存原指针，在自己的回调里转发一次。
2. `DrdynvcClientContext.custom` 同样被 core 占用（指向 `rdpChannels`），
   放不了自己的状态 → 实例走模块级 `ACTIVE`。前提是「同时只有一个 RDP 会话」，
   多会话时要改成按 context 查表。

### 接线

```
enable_display()（connect 之前）
  → LoadChannels 钩子里：注册 provider → SupportDisplayControl=TRUE
    → DynamicChannelArray 加 "Microsoft::Windows::RDS::DisplayControl"
    → freerdp_channels_client_load_ex(drdynvc_VirtualChannelEntryEx)
  → 每帧 bind_display()：取 drdynvc 接口 → 链式接管 OnChannelConnected
  → 回调里 name 命中 → 存 DispClientContext
  → resize_desktop(w,h) → SendMonitorLayout
```

### 界面（S9 欠的那块工具栏）

- 预设 1024×768 / 1280×720 / 1280×800 / 1600×900 / 1920×1080 / 2560×1440
- 自定义宽高（DragValue，松手才入队）；跟随窗口（按可用区域 × 像素密度，向下取偶数）
- **300ms 防抖**：拖窗口时可用区域每帧都在变，跟着发会把通道灌满
- 通道没就绪时整行置灰 + 写明「等待服务端建立显示通道」；
  失败原因红字显示在工具栏上，而不是只进日志
- 工具栏显示的是**远端真实尺寸**（`sync_to`），不是我们请求的尺寸——
  服务端会夹紧范围，写请求值等于骗人

### 验证（真机 192.0.2.20）

探针 `disp_probe`：

```
[探针] ✅ disp 通道已连接
[探针] 初始帧尺寸：Some((1024, 768))
[探针] 目标 1280×800 → 实际 Some((1280, 800)) ✅
[探针] 目标 1600×900 → 实际 Some((1600, 900)) ✅
```

FreeRDP 自己的日志确认插件被加载：

```
[drdynvc.client] - [dvcman_load_addin]: Loading Dynamic Virtual Channel
                  Microsoft::Windows::RDS::DisplayControl
```

界面路径（`DAISY_SMOKE_RDP_RESOLUTION=1600x900`，走与点击完全相同的那条链）：

```
03:17:03.987  无人值守分辨率钩子：请求 1600×900
03:17:04.306  [分辨率] 请求远端切到 1600×900   ← +318ms，防抖生效
03:17:04.332  [分辨率] 已请求远端切到 1600×900
```

截图核对：远端桌面从 4:3 变成 16:9，工具栏显示 `1600×900`。

522 测试通过，clippy 零警告。

### 顺手修的噪音

`[剪贴板] 读本地剪贴板失败` 原本是 INFO——而 macOS 剪贴板为空时 arboard
就返回这个错，我们每 500ms 轮询一次，实测每分钟刷一百多条。压到 DEBUG。

## 断开流程：先说清楚，再让用户决定（2026-11-05）

用户要求：远端断开后**弹框提示**，点「确定」保持当前页签、画面变空白，
给一个「重新连接」按钮，点它才重连——**不要倒计时自动重连**。

### 状态机

```text
Connecting ──首帧/Connected──▶ Live ──Ended(reason)──▶ Ended{ack:false}
                                                          │ 冻结最后一帧 + Modal
                                                          │ 点「确定」
                                                          ▼
                                                     Ended{ack:true}
                                                          │ 空白 + 「重新连接」
                                                          ▼
                                                      Connecting（重连）
```

| 阶段 | 画面 | 输入 |
| --- | --- | --- |
| `Ended{ack:false}` | 冻结最后一帧（看得清断开前是什么样），上面压一个 `egui::Modal` | 画面**不**接管键鼠——那条会话已经没有输入的去处 |
| `Ended{ack:true}` | 整块涂底色（`bg_base`），居中「远程桌面已断开」+ 原因 + 「重新连接」 | 只剩按钮可点 |

### 几个刻意的选择

1. **用 `Modal` 而不是 `Window`**：普通窗口下面那张冻结画面还能点，
   点下去就是往死掉的会话发输入。
2. **确认时才丢纹理**：`RdpStatus::Ended` 之后仍留着最后一帧，
   否则一断就黑屏，用户会以为是自己点坏了什么。
3. **重连从原参数重起**：`ConnectionParams` 在视图里留了一份
   （`RdpSession::spawn` 会吃掉它），重连前把纹理、光标、指针缓存、
   分辨率工具栏全部复位——否则新会话首帧之前会闪一下旧桌面。
4. **没有倒计时**：断线多半是主机或网络侧的问题，自动重连只会在对方
   还没恢复时反复撞墙，把日志刷满，也让人以为界面在自己乱动。

### 验证

- `disconnect_asks_first_then_reconnects_on_demand`：用 `127.0.0.1:1`
  （必然拒连）走完整条「断开 → 告知 → 确认 → 重连」，
  断言「未确认时不清空画面」「确认后纹理为空」「重连回到 Connecting」。
- 截图：`DAISY_SMOKE_RDP_ACK=1` 让应用直接跳到「已确认」那一页
  （点按钮脚本化不了），核对空白页与按钮位置。

### 新增的两个无人值守钩子

| 环境变量 | 作用 | 为什么需要 |
| --- | --- | --- |
| `DAISY_SMOKE_TERM_INPUT` | 往活动终端敲一串文本（`\n` → 回车） | 合成键盘事件要辅助功能授权，脚本化不了；终端断开提示只能靠它才能截图 |
| `DAISY_SMOKE_RDP_ACK` | 断开时直接进入「已确认」画面 | 弹框要人点「确定」，「点完之后那一页」否则截不到 |

## 证书指纹：把 R17 从「无条件信任」改成「首连记录、变更拒绝」（2026-11-07）

R17 是这份计划里唯一一个**用户完全无感知**的安全问题：`pre_connect` 里硬开
`IgnoreCertificate`，任何能截获流量的人都能冒充 RDP 服务端，而界面上一切正常。

### 为什么不能"直接打开校验"

自签名证书（绝大多数 Windows 机器的默认状态）用系统 CA 验不过，打开校验等于
自签名机器全部连不上。所以照 SSH `known_hosts` 的老路：

```text
库里没有这台机器的指纹  → 接受（仅本次），连上后写库并提示一次
库里有且一致            → 接受，静默
库里有但不一致          → 拒绝，说清楚「记录的是 X，本次是 Y」
```

### 三处必须对着源码确认的细节

1. **回调挂在哪里**：`VerifyCertificateEx` / `VerifyChangedCertificateEx` 是
   `freerdp` 结构体上的字段（不是 `rdpContext`），必须在 `freerdp_context_new`
   之前或连接之前挂上。
2. **`IgnoreCertificate` 在回调之前生效**：`tls.c` 里的判断顺序是
   `ExternalCertificateManagement` → `IgnoreCertificate` → `AuthenticationLevel==0`
   → 走证书链与 known_hosts → 才到我们的回调。所以这一步必须显式设 **0**，
   否则回调永远不被调用（原来硬开 1 正是这样"绕过"了校验）。
3. **返回 2 而不是 1**：1 = 接受并写入 FreeRDP 自己的 `known_hosts`，
   2 = 仅本次会话。只用 2 —— 事实来源只有 Daisy 的 SQLite；
   否则用户在 `xfreerdp` 里连过一次，Daisy 的判定就变得不可解释。

### 新增的存储

`rdp_certs(host_key, fingerprint, subject, issuer, added_at)`，迁移 v3。
与 `known_hosts` **分开建表**：SSH 存 `SHA256:base64` 公钥指纹，RDP 存证书的
sha256 十六进制串，格式与清理时机都不同；混表会让「清除 SSH 记录」顺手抹掉
RDP 的信任关系。

引号处理：指纹统一规范化（只留十六进制、转小写），比对前两边都过一遍——
FreeRDP 给的是 `aa:bb:cc:…`，不同来源可能大写或带空格。

### 错误文案（同一轮补的）

`AuthRejected` 原来只有一句「用户名或密码不正确」，把帐户禁用、密码过期、
没有远程桌面登录权限全说成了密码错。现在按 `ERRCONNECT_*` 分成 12 种，
每种一句能照做的话。

| 错误码 | 现在的文案 |
| --- | --- |
| 0x09 / 0x14 / 0x15 / 0x16 | 用户名或密码不正确 |
| 0x0E / 0x0F | 密码已过期，请先在 Windows 上修改密码再连 |
| 0x12 | 该帐户已被禁用，请联系管理员 |
| 0x13 | 密码已到期，必须先修改密码才能登录 |
| 0x17 / 0x18 / 0x19 | 登录受限 / 帐户锁定 / 帐户过期 |
| 0x1A | 该帐户没有远程桌面登录权限（「允许通过远程桌面服务登录」） |
| 0x1B | 没有提供凭据，或凭据缺失 |
| 0x1E | 服务端要求更强的认证（NLA / CredSSP） |

笼统的那批（0x01/0x03/0x06/0x07/0x08/0x0C/0x0D）改成「阶段 + 原始信息 + 常见原因」。
**0x0C 明确点到 CredSSP 加密 oracle 修复策略不一致**——这是补丁级别不同时
最常见的坑，而 FreeRDP 在 SSPI 层失败时连具体错误码都不设，只给这个笼统值。

> 顺带确认：`freerdp_get_last_error` 返回的是 `0x0002xxxx`（带类别位），
> 分类必须按 `code & 0xFFFF` 判。现有代码本来就做了这个掩码，没踩坑，
> 新增了用例把「带类别位」这件事钉住。

### FreeRDP 日志改成默认落盘

原来只有 `DAISY_FREERDP_LOG=1` 才开，且落在 `$TMPDIR`。问题：CredSSP 的真实
失败原因（`SEC_E_ALGORITHM_MISMATCH`）只写 WLog，不写进错误码——不落盘就等于没有。

现在：**默认** `WLOG_LEVEL=WARN`，落在**应用日志目录**的 `freerdp.log`
（设置页「打开日志目录」直接能看到）。`DAISY_FREERDP_LOG=1` 仍然只把
`cliprdr` 一个 tag 抬到 DEBUG，不把全局抬上去（否则画面/键盘日志会淹掉真正要看的内容）。

### 回归测试

| 测试 | 挡的是什么 |
| --- | --- |
| `certificate::tests::*`（9 条） | 判定规则、规范化、空指纹不放行 |
| `certificate_callbacks_are_registered` | 有人删掉注册就等于"不校验"，且编译不会报错 |
| `trampoline_accepts_first_sight_and_rejects_changed` | **真实指针路径**：instance → context 扩展内存 → guard |
| `trampoline_rejects_pem_payload` / `..._empty_fingerprint` | FreeRDP 改传 PEM 或空串时不能变成放行 |
| `auth_errors_say_what_to_do` | 6 类认证错误的文案各含关键词 |
| `security_negotiation_error_mentions_credssp` | 0x0C 必须点到加密 oracle，并保留原始信息 |
| `closing_an_earlier_tab...`（上一轮） | — |

### 验证状态

- **单测**：`daisy-rdp` 107 条全绿；工作区 567 条全绿，clippy 零警告。
- **真机**：❌ **未完成**。2026-11-07 目标机 `192.0.2.20` 不可达
  （ping 全丢、3389 无响应），`rdp_cert_probe` 只能验证到「TCP 连接失败」
  这条分支——顺便确认了新文案生效：
  ```
  ❌ 首连失败：RDP 连接失败：TCP 连接失败（The connection failed.）
  常见原因：端口填错、防火墙拦截、目标机器未开机。（错误码 0x00020006）
  ```
- 探针已就位：`cargo run -p daisy-app --example rdp_cert_probe`
  依次验证「首连 → 一致 → 改指纹被拒」。机器开机后跑一次即可闭环。

## IPv6：从「地址层通过」到「握手层通过」（S8-64d，2026-11-07）

R16 原本只到「地址能解析、TCP 能建」。这一轮把客户端侧能验的都验了，
并如实标出仍然缺的那一块。

### 先看 FreeRDP 到底怎么处理地址（读源码，不猜）

| 位置 | 事实 | 对 Daisy 的含义 |
| --- | --- | --- |
| `tcp.c::freerdp_tcp_resolve_host` | `ai_family = AF_UNSPEC` | 域名 / IPv4 / IPv6 都交给 `getaddrinfo`，无需分叉 |
| `tcp.c::freerdp_host_connect` | 逐个 `addrinfo` 尝试直到连上 | 双栈主机的回退由它自己做，客户端不用「优先 IPv6」开关 |
| `tcp.c::get_next_addrinfo` | 支持 `FreeRDP_ForceIPvX`（4/6） | 现代的「强制地址族」；`PreferIPv6OverIPv4` 已 `SETTINGS_DEPRECATED` |
| `settings_types_private.h` | `FreeRDP_IPv6Enabled` 由服务端回报推导 | 客户端**不该**去设置它 |

据此删掉了 `RdpTarget::prefer_ipv6`：它映射的是一个已弃用、且对结果没有影响的
开关。留着一个「永远不会被设成 true」的字段，比不留更容易误导后来的人。

### 真正的缺口：链路本地地址的 `%区域`

`fe80::` 开头的地址**每块网卡都有一个**，不带区域标识就分不清从哪出去。
原来 `HostAddr::parse` 直接 `Ipv6Addr::from_str`，`%en0` 一律解析失败——
也就是「IPv6 支持」在真实局域网里最常用的那种地址上其实是坏的。

现在：

```text
fe80::1%en0   →  host() = fe80::1%en0   （保留 %，交给 getaddrinfo 解 scope_id）
              →  display() = [fe80::1%en0]
FE80::1%EN0   →  归一成 fe80::1%en0     （接口名大小写不影响判等）
```

只做语法检查，不校验网卡是否存在：平台差异太大（`en0` / `eth0` / 数字索引），
在这里猜会把「地址写错」和「网卡没插」混成一句话。

另外 `%` 加进了域名的非法字符表——`192.0.2.1%en0` 这种「看着像地址」的输入
不会再被当成域名去查 DNS。

### 顺手：界面里的 `host:port`

`::1:3389` 分不清哪段是端口。四处拼接统一走 `daisy_core::endpoint()`：
IPv6 加方括号（`[::1]:3389`、`Administrator@[fe80::1%en0]:3389`），
代理下拉里的 `host:port` 同样处理。

### 验证（客户端侧）

**1. `daisy-rdp/tests/ipv6_transport.rs`（自动化，2 条）**

在 `::1` 上起一个只说 X.224 的假服务端（`TPKT + Connection Request/Confirm`
的字节照 `nego.c::nego_send_negotiation_response` 抄），让真正的 FreeRDP 连上去：

```text
getaddrinfo(AF_INET6) → socket → connect → TPKT 收发
  → X.224 CR 解析 → CC 解析 → 协商选中 PROTOCOL_RDP → 发 MCS Connect Initial
```

断言到 **MCS Connect Initial 的 BER 标记 `7F 65`**，而不只是「连上了」——
那可能是重连的 Connection Request。两条用例分别覆盖 `::1` 与 `fe80::1%lo0`
（后者证明 `%区域` 一路传到了 `getaddrinfo` 的 `scope_id`；没有 `%` 的
`fe80::1` 在同一台机器上连不上，正好是对照组）。

**2. 整个应用跑一遍（截图核对）**

`crates/daisy-rdp/examples/x224_stub.rs` 常驻桩 + 库里一台 `::1` 的主机：

```text
[桩] 来访 [::1]:49325
[桩] 收到 51 字节，X.224 码 0xE0（0xE0 = Connection Request）
[桩] 已回 Connection Confirm（选中 PROTOCOL_RDP）
[桩] 收到 427 字节，头部 03 00 01 AB 02 F0 80 7F —— 已到 MCS Connect Initial
[桩] 握手层验证通过（后续需要真正的 RDP 服务端）
```

应用侧的日志与界面都对得上（`传输层失败` 是因为桩在 MCS 之后主动断开，
不是 IPv6 的问题）：

```text
WARN RDP 会话「IPv6 回环」结束：RDP 连接失败：传输层失败（The connection transport layer failed.）
常见原因：端口填错、防火墙拦截、目标机器未开机。（错误码 0x0002000D）
```

### 顺手修的一处文案

截图时发现：**没连上**也写「远程桌面已断开」。用户会以为刚才那条会话被踢了，
而实际是地址 / 端口 / 凭据的问题。现在按「这条会话有没有出过画面」分开：

| 情形 | 标题 |
| --- | --- |
| 一次都没出过画面 | 无法连接远程桌面 |
| 曾经有画面 | 远程桌面已断开 |

正文同时剥掉重复的「RDP 连接失败：」前缀（标题已经说了），把真正的原因顶到第一行。
回归测试：`a_failed_connect_is_not_reported_as_a_disconnect`、
`reason_body_drops_the_redundant_prefix`。

### 仍然缺的（R16 降级但不关闭）

- **画面与输入没在 IPv6 上跑过**：这需要一个真正支持 IPv6 的 RDP 服务端。
  测试机是 VMware 虚机且未启用 IPv6，本机网段也没有全局 IPv6。
  机器启用 IPv6 后，用同一套地址（`[<IPv6>]:3389`）直接连一次即可闭环——
  代码路径与 IPv4 完全一致，差的只是一次实测。
- 服务端若只监听 IPv6，`getaddrinfo` 返回的地址族顺序由系统决定（RFC 6724），
  FreeRDP 会逐个重试，不需要额外开关。

## D1 · 证书指纹的查看与「重新信任」（2026-11-07）

写 `docs/PENDING-TESTS.md` 时顺着 P1 的步骤往下走，撞到一个自相矛盾的地方：

> 指纹变更时的错误文案：「…确认无误后可**先删除该主机的证书记录再连**。」

而界面上既看不到指纹，也没有删除入口。`Database::forget_rdp_cert` 是有的，
`Store` 没包装、更没接到 UI——也就是说，机器重装过的用户被指向了一条走不通的路。

### 补了什么

| 位置 | 改动 |
| --- | --- |
| `daisy-app/src/store.rs` | `forget_rdp_cert(host, port) -> Result<bool>`（true = 确实删了一条） |
| `daisy-app/src/views/host_form.rs` | 编辑 RDP 主机时多一节「证书指纹」：等宽显示 + 「重新信任」+ 一句什么时候该用的说明 |
| `daisy-app/src/main.rs` | 打开编辑表单时把指纹带进去（`open_edit_form`）；点击「重新信任」→ 删库 → toast |
| `examples/seed_cert.rs` | 夹具：往库里写一条假指纹 / 清掉，用于截图与「模拟指纹变了」 |

### 三个刻意的细节

1. **指纹只在「地址没改」时显示**。表单里改过地址 / 端口后，旧指纹就不属于新目标了，
   继续显示会让人以为「新地址也是这个指纹」；此时改为提示「保存后按新地址重新记录」。
   判定收在纯函数 `cert_applies()` 里，单测覆盖。
2. **按字节边界断行**：`ui.label` 默认会在任意位置折行，正好可能把 `aa:bb` 劈成
   `a` / `a:bb`，看一眼还以为指纹本身不对。`fingerprint_lines()` 每 8 个字节一行。
3. **点下去先抹掉再看库**：`take_forget_cert_request()` 取走点击时立刻清空界面上的
   指纹（反馈要即时），删库失败时应用层用 `set_known_cert()` 填回去并报错——
   界面不能一边说「已重新信任」一边还留着记录。

### 验证

- 新增 4 条测试，**工作区 583 全绿 / clippy 零警告**：
  `cert_applies_only_to_the_recorded_endpoint`、
  `forgetting_clears_the_shown_fingerprint_once`、
  `fingerprint_breaks_on_byte_boundaries`、
  `store::tests::rdp_certificate_can_be_forgotten`（记住 → 忘掉 → 再忘返回 false）。
- 截图核对：`docs/cert-panel.png`（`seed_cert` 灌假指纹 → `DAISY_SMOKE_OPEN=edit-host:…` 打开表单）。
  面板位于「测试连接」之后、「用户名」之前——它属于连接配置，但不该把端口和测试按钮拆开。
- **没做的**：按钮点击本身无法脚本化（合成点击被系统权限拦），所以「点一下真的删掉」
  只到单测与存储层往返这一层；真机上点一次即可确认（PENDING-TESTS 的 P1 会顺手带到）。

---

## 2026-11-11 · 真机回归：把 P1 / P3 / L5 / L6 一次做完

> 背景：`192.0.2.20` 从 11-07 起不可达，`docs/PENDING-TESTS.md` 里攒了 7 项真机待办。
> 今天通了（`ping` 0% 丢包、`nc 3389` 成功），照着那份清单跑了一遍。
> 结论：**除 IPv6 与三项必须人眼看的按键外，全部通过**，两个真实缺陷被顺手修掉。

### 1. 先补了「能自己敲键」的能力（本轮唯一代码改动）

以前的输入钩子只认 `win+r` 一个常量。可「远端注销」「粘贴非 ASCII 文本」这类验收
必须**在远端敲任意内容**，而脚本化点击 / 合成 HID 都被系统权限拦（见 `docs/UI-POLISH.md`）。

`DAISY_SMOKE_RDP_KEY` 因此改成一段脚本，`;` 分隔，四种步骤：

| 写法 | 含义 |
| --- | --- |
| `win+r` / `ctrl+a` / `enter` | 组合键（`+` 前的是按住不放的修饰键，抬起按**逆序**） |
| `type:shutdown /l` | 按 US 布局敲一串 ASCII，大写与上档符号自动加 Shift |
| `wait:1500` | 等 1.5 秒（远端弹窗、移焦点需要时间） |
| `move:x,y` / `click:x,y` / `wheel:x,y,-6` | 指针移动 / 左键单击 / 滚轮 N 格（桌面坐标） |

两步之间默认留 400 ms（`SMOKE_STEP_GAP`），并且**用 `request_repaint_after` 自己叫醒自己**——
桌面静止时没有输入事件，不申请重绘脚本就卡在中间不再推进。

一次真机踩到的坑写在这里：**远端刚登录时「服务器管理器」会抢焦点**。
`win+r` 后只等 1.5 s 就敲字，字符落到桌面上触发按首字母选中图标，`enter` 把 FileZilla 打开了。
同一脚本把等待加到 3 s 就稳定生效——`wait:` 不是保险，是必需品。

### 2. 逐项结果

| 项 | 判定 | 证据 |
| --- | --- | --- |
| P1 首连记录 | ✅ | 探针 `判定：FirstSight`，指纹 `f0:a3:ed:18:…:9f:3b:5b`，主体 `CN = WinServer1` |
| P1 二次直通 | ✅ | 探针 `判定：Match`；应用日志 `[证书] …判定 Match`，**不再**出现「首次连接」提示 |
| P1 改指纹被拒 | ✅ | `判定：Changed` → `RdpError::Certificate`，文案给出「记录为 de:ad:be:ef:de:ad:be:ef，本次为 f0:a3:…」 |
| 指纹落库 | ✅ | 连一次 GUI 后 `list_hosts` 显示 `RDP 证书 192.0.2.20:3389 → f0:a3:…`（此前是「未记录」） |
| 画面出图 | ✅ | 远端桌面 1280×800 完整显示（`docs/rdp-input-winr.png`） |
| 键盘（组合键） | ✅ | `win+r` → 远端弹出「运行」对话框，`docs/rdp-input-winr.png` |
| 键盘（整句文本） | ✅ | `type:shutdown /l` + `enter` → 服务端回 `The disconnection was initiated by the user logging off their session` |
| 鼠标点击 | ✅ | `click:14,776` → 开始菜单展开；`click:66,884`（1600×900 下）→ 任务栏 FileZilla 被最小化 |
| 滚轮 | ✅ | 记事本可见行 16–40 → 1–25（向上 8 格），`wheel` 逐格发 `WHEEL_DELTA` 倍数 |
| 分辨率切换 | ✅ | 工具栏 1600×900，远端桌面真的重排；切换后在新坐标上点击仍命中目标（`docs/rdp-resize-1600.png`） |
| 缩放「原始大小」 | ✅ | 按设备像素 1:1 居中绘制，比「适应窗口」小一半（`docs/rdp-scale-actual.png` 未收，见截图核对记录） |
| 剪贴板 mac → Windows | ✅ | 本机 2599 字中文写入远端记事本，40 行、全角标点与 `<>[]{}\|/@#$%^&*` 全部正确（`docs/rdp-clipboard-cn.png`） |
| 剪贴板 Windows → mac | ✅ | 远端「运行」框 `Ctrl+A` `Ctrl+C` → `pbpaste` 得到 `shutdown /l`；日志 `✅ 收到远端剪贴板文本 11 字符` |
| P3 远端注销 → 弹框 | ✅ | 「远程桌面已断开」+ 原因 + 「确定」（`docs/rdp-ended-dialog.png`） |
| P3 确定后空白页 | ✅ | 画面清空，只剩标题 / 原因 / 「重新连接」，**无自动重连**（`docs/rdp-ended-blank.png`） |

### 3. 仍然没验的（明确列为未验证，不写成通过）

| 项 | 为什么 |
| --- | --- |
| P2 IPv6 上的画面与输入 | 虚机没启用 IPv6：`ping6 ff02::1%en0` 的应答里没有它；按 MAC `00:0c:29:3b:d1:84` 推得的 `fe80::20c:29ff:fe3b:d184` 也是 100% 丢包。客户端侧协议层早已验过（`tests/ipv6_transport.rs`） |
| 断开后鼠标「不卡死」 | 需要真鼠标移一下看光标跟不跟手；代码路径由 `frozen_frame_keeps_the_local_cursor_visible` 挡住 |
| 鼠标侧键、CapsLock / NumLock / PrintScreen | egui 没有对应按键变体，八成发不出去；需要人在远端看指示灯 |
| 多显示器 / 高 DPI 组合 | 环境没有 |

### 4. 本轮回归

- `scripts/check.sh` 全绿：`fmt --check` → 工作区测试 **601 通过** → clippy 零警告 →
  Windows 目标交叉检查通过 → 界面冒烟通过。
- 新增 4 条单测（脚本解析、坏脚本报错、修饰键抬起顺序、Shift 按需插入）。

---

## 2026-12-07 Windows 客户端验收（0.3.16 / 0.3.17）

这一轮验收的是**反方向**：Daisy 跑在 Windows 上，去连别的机器。环境
`win-dev`（Win10 IoT LTSC x64，经 RDP 操作，无 SSH）。

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 构建 | ✅ | 0.3.16 首次全量 `1m 46s`；0.3.17 增量 `58.72s`，7 个 crate 全部编到当前版本 |
| 启动 | ✅ | 窗口标题 `Daisy 0.3.17`、右下角 `v0.3.17`，主机列表与本地 PowerShell 终端正常，无黑框控制台 |
| 数据目录 | ✅ | `%APPDATA%\Daisy` 下只有 `data` 一层，里面是 `daisy.db` / `key.bin` / `config.toml` / `logs`（`dir /b` 实测） |
| 文件剪贴板（Windows 端，延迟渲染） | ✅ | 本地只声明 `FILEDESCRIPTORW` + `FILECONTENTS`，粘贴时才 `IStream::Read` 拉字节；40 MB 级文件不再冻结界面，带系统进度框（`FD_PROGRESSUI`） |
| 文件剪贴板（macOS 端） | ✅ | 全量下载后落盘 `~/Library/Caches/Daisy/clipboard/<时间戳>/` 再挂 `file-url`，Finder 里 `⌘V` 可取；右键没有「粘贴项目」是系统限制，非缺陷 |
| 下载进度 | ✅ | 横幅显示 `已收 / 总计`，修掉了「一开局就 100%」（曾误用预分配缓冲的 `len()` 当已收字节） |
| 吞吐 | ✅ | 同一对机器 0.65 → 3.57 → 4.44 MB/s；块大小阶梯 1→2→4 MB，拟合上限约 5.3 MB/s（疑似链路真实上行） |
| 剪贴板缓存清理 | ✅ | 下一批整批替换 + 启动时清超过 24 小时的批次 |

仍未验：Windows 客户端侧的 SSH、代理隧道、RDP 分辨率与缩放（见
[`PLATFORM-WINDOWS.md`](PLATFORM-WINDOWS.md) §5.2）。
