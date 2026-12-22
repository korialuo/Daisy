# S1 · 风险预研结论

> 目的：判断 FreeRDP 能否在 macOS 上作为库集成进 Rust 应用。
> 结论决定后续是否继续 FreeRDP 路线，还是要退回 ironrdp。

**当前状态：S1 全部完成（步骤 6 与 8 见下文）**

| # | 步骤 | 状态 |
| --- | --- | --- |
| 5 | CMake 构建 FreeRDP 静态库 | **通过** |
| 6 | C demo 连接真实 Windows 并拿到首帧 | **通过** |
| 7 | bindgen 生成 Rust 绑定 + Rust demo | **通过** |
| 8 | 汇总结论 | **通过 —— 继续 FreeRDP 路线** |

---

## S1-5 结论：**通过**

### 事实数据

| 项 | 值 |
| --- | --- |
| 环境 | macOS 26.6.2 / arm64 |
| FreeRDP 版本 | 3.32.1 |
| 构建模式 | 静态库（`BUILD_SHARED_LIBS=OFF`） |
| 构建系统 | CMake 4.4.4 + Ninja 1.13.2 |
| 耗时 | 全量 clean 构建在一次工具调用内完成（未精确计时） |
| 头文件 | 265 个 |
| 静态库 | `libfreerdp3.a` 6.2M / `libwinpr3.a` 1.9M / `libfreerdp-client3.a` 1.5M / `libwinpr-tools3.a` 41K |

### 链接验证结果

`spike/freerdp_c/link_check.c` 编译、链接、运行全部通过：

```
FreeRDP version : 3.32.1
version number  : 3.32.1
resolution      : 1920x1080
OK: 静态库链接与 settings 往返均正常
```

验证了：静态库无缺失符号、`rdpSettings` 生命周期可用、`freerdp_settings_set_uint32`/`get_uint32` 往返正确。

复现：`./spike/freerdp_c/build.sh`

### 踩坑记录

| # | 问题 | 处理 |
| --- | --- | --- |
| 1 | `channels/urbdrc` 强依赖 libusb-1.0，未安装导致 CMake 生成失败 | `-DCHANNEL_URBDRC=OFF`（USB 重定向用不到） |
| 2 | `dsp.c` 找不到 `opus/opus.h` | `-DWITH_OPUS=OFF`（v1 不要音频；Homebrew 的 opus.pc 与 FreeRDP include 风格不兼容） |
| 3 | `which openssl` 指向 conda 的 3.5.7，会链错 | 显式设 `PKG_CONFIG_PATH` / `CMAKE_PREFIX_PATH` 指向 brew 的 openssl@3 |
| 4 | Ninja 构建报 `failed recompaction: Operation not permitted` | 沙箱拒绝工作区内的 file-delete，构建命令必须前台 + 免沙箱执行 |

### 风险判定更新（S1-5 后）

| 风险 | 原等级 | 现状 |
| --- | --- | --- |
| R1 FreeRDP FFI 封装复杂度 | 高 | **未降级**。本次只验证了构建与基础链接，C 回调跨 FFI 边界、线程安全、生命周期管理都还没碰。真实风险要等 S1-7 才见分晓 |
| R3 macOS 上依赖 X11/Cocoa 窗口 | 中 | **已排除**。`WITH_X11=OFF` + `WITH_CLIENT=OFF` 只产出库，不初始化自带窗口 |
| R9 OpenSSL 动态依赖 | 新增 | 产物仍动态依赖 `/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib`，S10 打包必须随包分发或改静态 OpenSSL |

---

## S1-7 结论：**通过**

### 验证方式

`spike/freerdp_rs/` 独立 Cargo 工程，`build.rs` 调 bindgen 生成绑定，Rust 侧静态链接 FreeRDP 并调用 FFI。

**刻意收窄验证范围**：只放行 `freerdp_get_version_string` / `freerdp_get_version` / `freerdp_settings_new` / `freerdp_settings_free` 与类型 `rdpSettings`，证明「工具链通」即可，不做全量绑定。

### 实测结果

```
== bindgen 生成的绑定 ==
rdpSettings 大小 : 42496 bytes
FreeRDP version : 3.32.1
version number  : 3.32.1
settings ptr    : 0xb57400000
settings 已释放
OK: bindgen 绑定、静态链接、FFI 调用全部正常
```

覆盖了 FFI 封装的三种基本形态：

| 形态 | 验证点 |
| --- | --- |
| 返回 `const char*` | 符号解析 + `CStr` 转换 |
| 输出参数 `int*` | 跨边界写指针 |
| 不透明指针 `rdpSettings*` | 分配 / 释放，即 RAII 封装的核心模式 |

### 环境数据

| 项 | 值 |
| --- | --- |
| bindgen | 0.73.2（`cargo add --build bindgen` 自动选定） |
| libclang | Xcode CLT 自带 `/Library/Developer/CommandLineTools/usr/lib/libclang.dylib`，无额外安装 |
| 冷编译 | 9.87s |
| 质量门 | `cargo fmt --check` 通过；`cargo clippy --all-targets -- -D warnings` 零警告（需为 bindgen 输出放行特定 lint，见下） |

### 两个必须提前知道的问题

**问题一：bindgen 输出过不了 `-D warnings`。**

bindgen 生成的是 C 风格类型名，会命中 `clippy::upper_case_acronyms`：

```
error: name `BOOL` contains a capitalized acronym
error: name `BYTE` contains a capitalized acronym
error: name `WCHAR` / `LONG` / `ULONG` / `WORD` / `DWORD` / `SYSTEMTIME` ...
```

处置：把放行 lint 的范围**限定在 FFI 绑定所在的模块内**，而不是 crate 级全局关掉。

```rust
#[allow(non_upper_case_globals, non_camel_case_types, non_snake_case,
        dead_code, clippy::upper_case_acronyms)]
mod host { /* include!(bindings.rs) */ }
```

S8 的 `daisy-rdp` 必须采用同样做法，否则 `-D warnings` 会直接卡住构建。

**问题二：调用 bindgen 的 crate 无法做 Windows 交叉 check。**

`cargo check --target x86_64-pc-windows-msvc` 会失败：

```
fatal error: 'stdlib.h' file not found
  --> vendor/dist/freerdp-macos-arm64/include/winpr3/winpr/platform.h:23:10
```

bindgen 必须按**目标平台**解析系统头文件，macOS 上没有 Windows SDK。处置：`build.rs` 判断 `CARGO_CFG_TARGET_OS`，非宿主平台时跳过 bindgen 与链接配置，只写占位绑定文件；`main.rs` 用 `#[cfg(target_os = "macos")]` 隔离真实 FFI 代码。

**代价：`daisy-rdp` 的交叉 check 只是「Rust 侧能过」，它的 Windows 兼容性只能在 S11 的 Windows 机器上验证。** 纯 Rust crate（`daisy-core` / `daisy-store` / `daisy-ssh` / `daisy-net` / `daisy-app`）不受影响。

### 链接配置要点

`build.rs` 里完成的链接配置，S8 可直接沿用：

1. `rustc-link-search` 指向 `vendor/dist/freerdp-macos-*/lib` 与 `lib/freerdp3`
2. 静态库顺序：`freerdp-client3` → `freerdp3` → `winpr3`（依赖方在前）
3. OpenSSL 走 `brew --prefix openssl@3` 动态定位，`-lssl -lcrypto -lz`
4. 六个 macOS 系统框架：CoreFoundation / Security / SystemConfiguration / CoreServices / IOKit / Foundation

### 风险判定更新

| 风险 | S1-5 后 | S1-7 后 |
| --- | --- | --- |
| R1 FFI 封装复杂度 | 高 | **仍为高，但工具链层面已排除障碍**。bindgen 能正确解析 FreeRDP 的复杂头文件（`rdpSettings` 达 42KB），链接与调用无障碍。真正的硬骨头只剩**回调 trampoline**（FreeRDP 在工作线程回调渲染/剪贴板，需要 `extern "C"` 函数指针 + 用户数据指针回传 Rust）以及**跨线程帧投递**，这部分必须等 S8 才能真正验证 |
| R9 OpenSSL 动态依赖 | 新增 | **同样适用于 Rust 产物**。`otool -L` 确认 Rust 二进制同样依赖 `libssl.3.dylib` / `libcrypto.3.dylib`，S10 打包时一并处理 |

---

## S1-6 结论：**通过**

测试目标：`192.0.2.20:3389`，1024×768，Administrator 账户（凭据不落盘，仅通过 `DAISY_RDP_PASSWORD` 环境变量传入）。

**结果**：连接成功，抓到真实画面并导出 PNG，肉眼确认内容与颜色均正确（Windows 服务器管理器仪表板）。分辨率切换验证：800×600 / 1024×768 / 1280×720 三种均能正确出图，服务端 UI 跟随重排。

```
目标 192.0.2.20:3389  用户 Administrator  分辨率 1024x768  稳定期 6000 ms
连接成功，等待画面稳定 ...
已写出 first_frame.png（共处理 41 个绘制帧）
gdi_init_ex: Local framebuffer format  PIXEL_FORMAT_XRGB32
gdi_init_ex: Remote framebuffer format PIXEL_FORMAT_RGB16
```

复现：`./spike/freerdp_c/build.sh rdp_capture && DAISY_RDP_PASSWORD=xxx ./spike/freerdp_c/rdp_capture <host>`

### 五个必须提前知道的坑

**坑 1：`freerdp_client_context_new` 对树外客户端不可用。**

官方 `client/Sample` 用的是高层次 API，要求自定义 context 继承 `rdpClientContext`。但该类型的完整定义在**未安装的私有头** `client/common/client_context.h`，公开头文件只有前向声明。树外代码无法 `sizeof` 它，传 `sizeof(rdpContext)` 会被库判定为 APPLICATION BUG：

```
[APPLICATION BUG] Function must be called with a context based on rdpClientContext!
[APPLICATION BUG] sizeof(rdpClientContext)[3048] > instance->ContextSize[1064]
```

**处置**：走底层 API —— `freerdp_new()` → 覆盖 `instance->ContextSize` → `freerdp_context_new()`。`rdpContext` 是完整公开的结构体，可安全继承。这条路径不依赖 client common，S8 应沿用。

> 同时意味着：**需要把 `libfreerdp-client3.a` 从链接列表里去掉**，改链 `libfreerdp3.a` + `libwinpr3.a`。S8 要注意。

**坑 2：FreeRDP 会让本机代理劫持 RDP 连接。**

本机开着 ClashX 时，FreeRDP 读到代理配置并把 RDP 流量导过去：

```
[INFO][com.freerdp.core.proxy] - [proxy_parse_uri]: Parsed proxy configuration: http://127.0.0.1:55096
[ERROR][com.freerdp.core.nego] - [nego_connect]: Failed to connect
[ERROR][com.freerdp.core] - ERRCONNECT_SECURITY_NEGO_CONNECT_FAILED [0x0002000C]
```

**处置**：必须显式关闭 —— `freerdp_settings_set_uint32(settings, FreeRDP_ProxyType, PROXY_TYPE_NONE)`。注意只 unset 环境变量不够可靠，FreeRDP 在 macOS 上还会读系统代理配置（我们链接了 SystemConfiguration 框架）。

> **这条对 Daisy 尤其重要**：Daisy 本身就要做代理功能，代理必须是**显式配置项**，绝不能让环境变量或系统设置悄悄改变连接行为。

**坑 3：首帧是全黑的。**

`EndPaint` 第一次触发时远端桌面还没画完，此刻导出只能得到一张纯黑 PNG（2.3 KB）。

**处置**：不要「拿到第一帧就收工」，而是持续覆盖帧缓冲，按 settle 时长（默认 5 秒）后再导出最新帧。实测 6 秒稳定期内约产生 40 个绘制帧。

**坑 4：像素格式名按内存字节序命名，不是逻辑通道顺序。**

FreeRDP 里 `BGRA32` 在内存中是 `B,G,R,A`，`XRGB32` 在内存中是 `X,R,G,B`。按直觉的 `B,G,R,X` 去读 `XRGB32`，蓝通道会取到 `X`（值为 0），画面整体**偏黄**。

**处置**：`XRGB32` 取 `R=src[1], G=src[2], B=src[3]`。这个坑在 S8 用 egui 上传纹理时会再遇到一次，届时直接传原生格式的纹理更省事。

**坑 5：Windows 会对同一账户的并发会话限流。**

连续快速重连会报配置错误：

```
连接失败：A configuration error prevented a connection to be established. (0x00020001)
```

等几秒后重连即恢复。编写自动化测试时要在会话之间留间隔，或确保上一会话已完全释放。

### 其它实现细节

| 项 | 说明 |
| --- | --- |
| 必备回调 | `BeginPaint` / `EndPaint` / `DesktopResize` 三个，挂在 `context->update` 上 |
| 帧来源 | `context->gdi->primary_buffer`，尺寸取 `gdi->width/height`，行宽用 `gdi->stride` |
| 行宽注意 | `stride` 不等于 `width × 4`。实测 1024 宽的 stride 是 **4096**，必须用 stride 而非 width*4 |
| GDI 初始化 | `gdi_init(instance, PIXEL_FORMAT_XRGB32)`，在 `PostConnect` 里调用 |
| 释放 | `PostDisconnect` 里 `gdi_free(instance)` |
| PNG 输出 | 直接基于已链接的 zlib 手写 PNG 编码，不引入 libpng |
| 窗口 | **完全没有窗口**，纯库模式渲染到内存缓冲，正是 Daisy 需要的模式 |

## S1-8 结论：**继续 FreeRDP 路线**

剩余待验证项（归 S8）：

1. **C 回调 trampoline** —— 把 RSS 回调接进 Rust，处理 user data 指针与线程安全（R1 的真正难点）
2. **动态分辨率** —— 本次只验证了**连接时指定分辨率**（800×600 / 1024×768 / 1280×720 均正确）。会话中通过 `disp` 通道 `SendMonitorLayout` 主动改分辨率、以及服务端主动 `DesktopResize` 均**未验证**
3. **画面缩放** —— 属本地渲染范畴，预研阶段不涉及，S8 随 egui 纹理绘制一起做（含鼠标坐标反变换与 HiDPI）
4. **剪贴板** —— `cliprdr` 双向文本
5. **输入注入** —— 键鼠事件派发

> 本次实测确认 `disp` 通道已编入静态库（构建日志有 `Adding DYNAMIC channel client server "disp"`），但尚未接入客户端上下文，S8 需要注册 `DispClientContext` 并设 `FreeRDP_SupportDisplayControl = TRUE`。

**Windows 测试机凭据不写入仓库**，仅通过环境变量传入。

---

## 追加验证：地址支持（域名 / IPv4 / IPv6）

**背景**：需求要求 RDP 与 SSH 都支持 IP 地址、域名，以及 IPv6。

**FreeRDP 侧读源码得到的结论**（`libfreerdp/core/tcp.c`）：

```c
struct addrinfo hints = { .ai_family = AF_UNSPEC,
                          .ai_socktype = SOCK_STREAM,
                          .ai_flags = ai_flags };
status = getaddrinfo(hostname, service, &hints, &result);
```

`AF_UNSPEC` → 三种写法都能解析；随后的连接循环逐个尝试返回的地址直到连上，
**双栈回退是它自己做的**。另有 `FreeRDP_PreferIPv6OverIPv4` 可把 IPv6 排到前面。
注意 `FreeRDP_IPv6Enabled` **不是输入项**，它由服务端返回的地址族推导。

**实测**（`spike/rdp_addr_probe.sh`，用本地假监听器证明地址层）：

| 用例 | host 参数 | 结果 |
| --- | --- | --- |
| IPv4 字面量 | `127.0.0.1` | ✓ 落到 v4 |
| IPv6 裸字面量 | `::1` | ✓ 落到 v6 |
| IPv6 带方括号 | `[::1]` | ✓ **连接失败**（见下） |
| 域名（双栈都听） | `localhost` | ✓ 落到 v6（RFC 6724 顺序） |
| 域名回退 | `localhost` | ✓ 只剩 v4 监听时落到 v4 |
| **真实主机 IPv4** | `192.0.2.20` | ✓ 出图 38 920 字节 |

**关键发现：`getaddrinfo` 不接受方括号。** 把 `[::1]` 作为主机名传给 FreeRDP
会直接解析失败（上表第三行的「连接失败」就是证据）。而用户在界面里很可能
填 `[::1]`（URL 惯例），所以必须在入口剥掉——
这正是 `daisy-core::HostAddr` / `daisy_rdp::RdpTarget` 存在的理由。

**未完成的部分**：真实的 **RDP over IPv6 协议层**没跑过。本机所在网段
（192.0.2.0/24）经 en0 没有全局 IPv6；测试用的 Windows 机器是 VMware 虚机
（MAC `0:c:29:3b:d1:84` 属 VMware OUI），对链路本地地址探测无响应，
即未启用 IPv6。**当前没有可用的 IPv6 RDP 目标**，留作 S8/S11 验收项（PLAN.md R16）。

**SSH 侧的 IPv6 已端到端验证**：`daisy-ssh` 的测试服务端可绑到 `[::1]`，
在它上面完整跑通了握手 + 密码认证 + 远端 PTY + 双向数据 + resize（见
`crates/daisy-ssh/src/e2e.rs` 的 `ipv6_connection_supports_a_full_shell_session`）。
