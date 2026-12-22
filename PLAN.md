# Daisy 开发计划

> 跨平台（macOS / Windows）远程连接工具 · Rust 实现  
> 文档版本：v1.9 · 2026-11-07
>
> 变更记录
>
> - v1.9 **S11 开工（Windows 侧）**：新增 `docs/PLATFORM-WINDOWS.md`（状态矩阵，逐项标「已验证 / 代码就绪未验证 / 未开始」）与 `docs/DEVENV-WINDOWS.md`。**推翻 D1b**：`scripts/cc-stub.sh` + `scripts/check-windows.sh` 让全工作区（含 `--all-targets`）在 Windows 目标下 check + clippy 双零，带原生 C 依赖的 crate 不再需要排除。代码侧完成 `windows_subsystem`、DPAPI 主密钥（`DpapiKey` + 5 条单测）、PowerShell UTF-8 初始化、NSimSun 等宽中文、`.ico` + exe 资源、`build.rs` 的 Windows 分支、两个 PowerShell 构建脚本。新增风险 R19–R23；R2 改为「进行中」
> - v1.8 **S7 代理隧道落地**：`daisy-net` 补 SOCKS5（RFC 1928/1929）、HTTP CONNECT（Basic）两个 `Dialer` 实现、`ProxyDialer`/`ProxyEndpoint` 统一抽象、`LocalForward` 本地端口桥接器；`daisy-ssh` 补 `JumpDialer`（direct-tcpip 通道当传输层）与 `connect_via_jump`。真实链路验收：`ssh -D` SOCKS5 + tinyproxy HTTP CONNECT 均读到目标 banner，SSH 经 SOCKS5 全 7 项通过，经跳板机成功连通。新增 §5.13「代理隧道」记录两个实测坑（SOCKS5 匿名认证的竞态、`Cursor` 不能当双向流）
> - v1.7 S6-50 真实主机验收完成：风险 R15 闭合。新增 `docs/ACCEPTANCE-S6.md`（完整证据）；§5.11 新增第三个实测坑——`Eof` 不是结束信号，`exit-status` 在它之后（本地测试服务端顺序写反，掩盖了这个 bug）
> - v1.6 地址支持明确化：新增 §5.12「域名 / IPv4 / IPv6」。SSH 与 RDP 共用 `daisy-core::HostAddr` 的解析规则（IPv6 归一、方括号剥除、错误提前拦）；两侧提供语义一致的 IPv6 优先开关。补 `daisy-rdp/src/target.rs`（FreeRDP 设置映射）
> - v1.5 SSH 层落地（S6）：§5.2 补充实现要点；新增 §5.11 russh 0.64 API 备注；新增风险 R14、R15
> - v1.4 RDP 分辨率与缩放升为显式硬需求：§5.4 重写为「分辨率与缩放」，拆开两个正交能力，补 HiDPI 与坐标反变换；新增风险 R10–R13
> - v1.3 澄清平台策略：开发阶段只用 macOS；Windows 适配是开发完成后的必经阶段（S11）。补充「跨平台开发纪律」章节
> - v1.2 开发阶段只用 macOS：Windows 构建环境与安装包在开发期不处理；风险 R3 已验证排除；新增 R9（OpenSSL 动态依赖）
> - v1.1 新增 SSH 认证章节（密码 + RSA 私钥），更新 hosts 表结构、M2/M5 任务、风险登记
> - v1.0 初稿

---

## 1. 项目目标

一个简单好用的远程连接客户端，覆盖四类核心能力：

| 能力         | 要求                                                        |
| ---------- | --------------------------------------------------------- |
| **SSH 终端** | 真彩色、可换字体、可换配色方案、可调字号                                      |
| **SSH 认证** | 连接 Linux 主机，支持**密码认证**与 **RSA 私钥认证**两种方式                  |
| **RDP 远控** | 基于 FreeRDP；支持复制粘贴、键鼠远控；**远端分辨率可调（预设 / 自定义 / 跟随窗口）+ 画面缩放** |
| **代理连接**   | 通过 SOCKS5 / HTTP 代理端口连接任意远端主机                             |

附加要求：

- 远程主机地址与凭据保存在本地 SQLite，**数据库整体加密**（SQLCipher）
- 主密钥由程序内置，用户无感知
- 界面简洁，开箱即用

---

## 2. 已确认的技术决策

| # | 决策项    | 结论                                | 说明                                                                   |
| - | ------ | --------------------------------- | -------------------------------------------------------------------- |
| 1 | UI 框架  | **egui / eframe**                 | RDP 帧直传 GPU 纹理，无 IPC 瓶颈；纯 Rust 单语言，跨平台编译干净                           |
| 2 | RDP 实现 | **FreeRDP 3.x via FFI (bindgen)** | 库模式集成，不使用其自带窗口；渲染交给 egui                                             |
| 3 | 主密钥策略  | **硬编码 + 钥匙串可选**                   | 默认内置密钥开箱即用；同时实现 `KeyProvider` 抽象，后续可切 macOS Keychain / Windows DPAPI |

---

## 3. 技术选型总表

| 层        | 选型                                                | 版本策略                        | 选型理由                                     |
| -------- | ------------------------------------------------- | --------------------------- | ---------------------------------------- |
| GUI      | `eframe` / `egui`                                 | **0.36**（已锁于 workspace 依赖表） | 纹理直传、字体系统完善、单文件交付                        |
| 终端模型     | `alacritty_terminal`                              | 随 alacritty 主线              | VTE 解析 + 网格状态最成熟，真彩色/属性完整                |
| 终端 PTY   | `portable-pty`                                    | —                           | 统一 ConPTY (Windows) 与 forkpty (Unix)     |
| 终端渲染     | egui painter + 字形图集                               | 自研                          | 支持任意 TTF/OTF、连字、主题配色                     |
| SSH      | `russh` + `russh-keys`                            | 0.4x+                       | 纯 Rust，无 libssh2 C 依赖                    |
| SSH 私钥解析 | `russh-keys`（内含 `ssh-key`）                        | —                           | 覆盖 PKCS#1 / PKCS#8 / OpenSSH 新格式，含口令加密私钥 |
| 代理       | `tokio-socks` + 自研 HTTP CONNECT                   | —                           | SOCKS5 / HTTP 双向支持                       |
| RDP      | FreeRDP 3.x (C) + `bindgen`                       | vendor 源码                   | 功能覆盖最全                                   |
| 存储       | `rusqlite` + `bundled-sqlcipher-vendored-openssl` | —                           | 全库加密，OpenSSL 自带免环境依赖                     |
| 字段加密     | `aes-gcm` + `hkdf`                                | —                           | 密码字段二次加密                                 |
| 异步运行时    | `tokio`                                           | 1.x                         | SSH / 隧道 / 定时任务统一                        |
| 错误处理     | `thiserror`（库）+ `anyhow`（应用层）                     | —                           | 库导出结构化错误，应用层聚合                           |
| 日志       | `tracing` + `tracing-subscriber`                  | —                           | 分级日志，落盘 + 控制台                            |
| 序列化      | `serde` + `serde_json`（结构化数据）/ `toml`（配置文件）       | —                           |                                          |
| 打包       | `cargo-bundle` (dmg) + WiX/NSIS (msi)             | —                           |                                          |

---

## 4. 架构

### 4.1 分层

```
┌─────────────────────────────────────────────────────────┐
│  daisy-app    egui 桌面壳                                │
│  标签页 · 会话列表 · 设置面板 · 主题                       │
└──────┬───────┬───────┬───────┬───────┬──────────────────┘
       ▼       ▼       ▼       ▼       ▼
   daisy-  daisy-  daisy-  daisy-  daisy-
    term    ssh     rdp     net    store
       │       │       │       │       │
       ▼       ▼       ▼       ▼       ▼
    TTY层  SSH引擎  RDP引擎  隧道层  存储层
  ConPTY/  russh  FreeRDP SOCKS5  SQLCipher
  forkpty        3.x FFI   /HTTP
```

### 4.2 目录结构

```
daisy/
├─ Cargo.toml                  # workspace 根
├─ rust-toolchain.toml         # 固定工具链版本
├─ PLAN.md                     # 本文档
├─ crates/
│  ├─ daisy-app/               # egui 界面层
│  │  └─ src/{main.rs, app.rs, views/, widgets/, theme.rs}
│  ├─ daisy-core/              # 领域模型、配置、事件总线、KeyProvider
│  ├─ daisy-store/             # SQLCipher 持久化 + schema 迁移
│  ├─ daisy-ssh/               # russh 会话管理
│  ├─ daisy-term/              # alacritty_terminal 封装 + egui 渲染后端
│  ├─ daisy-rdp/               # FreeRDP FFI 封装
│  └─ daisy-net/               # 代理隧道 + 本地端口转发
├─ vendor/freerdp/             # FreeRDP 3.32.1 源码（脚本拉取，不入库）
├─ assets/fonts/               # 内置 JetBrains Mono Nerd Font
├─ assets/themes/              # 终端配色 TOML
└─ build/                      # 打包脚本
```

### 4.3 模块职责

| Crate         | 职责                                                                    | 对外接口                                                   |
| ------------- | --------------------------------------------------------------------- | ------------------------------------------------------ |
| `daisy-app`   | 全部 UI 与交互状态。持有各会话的渲染句柄                                                | —                                                      |
| `daisy-core`  | `Host` / `Proxy` / `Group` 模型；`AppConfig`；跨模块事件总线；`KeyProvider` trait | 公共类型定义                                                 |
| `daisy-store` | 建库、迁移、CRUD、凭据加解密                                                      | `Store::open(path, key_provider)`                      |
| `daisy-ssh`   | 连接、认证（密码 / 私钥）、通道、PTY 请求、窗口 resize                                    | `SshSession::connect(host, proxy)`                     |
| `daisy-term`  | PTY 读写线程、VTE 状态机、单元格网格、绘制到 egui                                       | `Terminal::feed(bytes)` / `Terminal::paint(ui)`        |
| `daisy-rdp`   | FreeRDP 上下文生命周期、帧回调 → 纹理、输入注入、剪贴板桥接                                   | `RdpSession::new(cfg)` + 回调通道                          |
| `daisy-net`   | SOCKS5 / HTTP CONNECT 握手；本地监听器 ↔ 远端 TCP 桥接                            | `Tunnel::connect(target)` / `LocalForward::spawn(...)` |

---

## 5. 关键设计

### 5.1 代理隧道

**问题**：FreeRDP 原生不支持 SOCKS5；russh 可以接管任意 `AsyncRead + AsyncWrite`。

**方案**：`daisy-net` 提供两种消费方式，共用同一套握手实现。

```
SSH 路径：  russh ──直接──> Tunnel(AsyncRead+AsyncWrite) ──> SOCKS5/HTTP ──> 远端 22
RDP 路径：  FreeRDP ──TCP──> 127.0.0.1:<临时端口>  (LocalForward 桥接)
                                   └──> SOCKS5/HTTP ──> 远端 3389
```

- `LocalForward` 启动时绑定 `127.0.0.1:0` 由系统分配端口，会话结束自动释放
- 支持 `ProxyJump`（SSH 跳板机）：先建 SSH 会话，再在其上开 `direct-tcpip` 通道
- 代理凭据同样从加密库读取，不落明文

**已落地的接口**（S6 步骤 39）：`daisy-net` 的 [`Dialer`](crates/daisy-net/src/dialer.rs)
trait 把「怎么到达目标」收成一个口子，S6 只有直连实现，S7 补 SOCKS5 与 HTTP CONNECT。
SSH 侧已经改成经 `Dialer` 取字节流再交给 russh，**所以 S7 换代理时 SSH 层不用改**。

失败原因必须分细，因为界面要给出可操作的提示：`Resolve`（域名查不到）、
`Refused`（端口没人听）、`Timeout`（被丢弃）三者对用户意味着完全不同的下一步。

### 5.2 SSH 认证

连接 Linux 主机支持两种认证方式，新建主机时选择，也可配置为自动回退。

| 方式           | 实现                                                                                                                         |
| ------------ | -------------------------------------------------------------------------------------------------------------------------- |
| **密码认证**     | 密码经 AES-256-GCM 加密存于 `hosts.secret_enc`；连接时解密交给 russh `Auth::Password`。明文只在内存短暂存在，不落盘、不进日志                                 |
| **RSA 私钥认证** | 用户指定私钥文件（默认扫描 `~/.ssh/id_rsa`、`~/.ssh/id_rsa.pem`）；支持 PKCS#1、PKCS#8、OpenSSH 新格式；支持带口令的加密私钥，口令存于 `hosts.key_passphrase_enc` |

**签名算法协商**（按优先级）：

1. `rsa-sha2-512`
2. `rsa-sha2-256`
3. `ssh-rsa`（SHA-1）—— 仅在勾选"兼容旧服务器"时启用

> OpenSSH 8.8 起默认禁用 `ssh-rsa`。Daisy 默认只走 `rsa-sha2-*`；遇到仅支持 SHA-1 的老旧服务器时，由用户显式开启兼容开关，UI 同步给出安全提示。

**认证顺序**：`publickey` → `password`。若主机配置锁定了单一方式，则只尝试该方式。

**私钥解析**：基于 `ssh-key`，同一条代码路径天然兼容 ed25519 / ECDSA 私钥；UI 上仍只暴露"密码"与"RSA 私钥"两个选项，不加多余入口。

**主机密钥校验**：首次连接展示指纹并写入 `known_hosts` 表；指纹变化时硬性阻断，需用户手动确认。

**落地要点（S6 实现后补充）**：

- **走 `Dialer` 而不是 `russh::client::connect`**。后者内部直接开 TCP，会把 S7
  的代理隧道挡在门外。Daisy 用 [`Dialer`](crates/daisy-net/src/dialer.rs) 先拿到字节流，
  再交给 `russh::client::connect_stream`——换代理时 SSH 层一行都不用改。
- **主机密钥核对用指纹，不用算法名**。同一把 RSA 主机密钥在 `ssh-rsa` /
  `rsa-sha2-512` 两种协商下名字不同，但指纹（公钥内容的摘要）相同。
  按算法名比会造成假警报。
- **`HostKeyPolicy` 把「接受」与「记录」分开**：首次连接接受未知密钥，同时把
  结论 [`HostKeyVerdict::Unknown`] 报给上层，由界面决定是否保存；
  已有记录但不匹配时直接拒绝连接，并把「记录值 / 本次值」两个指纹都带进错误里。
- **RSA 策略的解析规则**（见 `key::RsaSigningPolicy::resolve`）需要区分三种服务端能力：

  | 服务端 `server-sig-algs` | 现代策略 | 兼容策略 |
  | --- | --- | --- |
  | 明确支持 `rsa-sha2-512/256` | 用它 | 用它 |
  | 只声明 `ssh-rsa`（SHA-1） | **报错**，提示开启兼容开关 | 用 SHA-1 |
  | 未声明 | 默认按 `rsa-sha2-512` 试 | 用 SHA-1 |

- **认证记录要带出去**。`SshSession::auth_attempts()` 保留每次尝试与结果，
  界面才能说清「公钥被拒、改用密码成功」而不是含糊的「登录成功」。

**两个随附的可执行工具**（都在 `daisy-ssh/examples/`，走 Daisy 自己的实现，
不借助系统 `ssh`）：

| 示例 | 用途 |
| --- | --- |
| `acceptance.rs` | S6-50 验收：7 项检查（主机密钥 / 认证 / 远端 shell / 双向流 / 初始尺寸 / resize / 退出码），任一失败即非 0 退出。用法见 [docs/ACCEPTANCE-S6.md](./docs/ACCEPTANCE-S6.md) |
| `remote_exec.rs` | 一次性远程命令。走 `exec` 通道（无 PTY、不走登录 shell），退出码原样透传。用于脚本化运维 |

### 5.3 RDP 渲染管线

```
FreeRDP 内部线程
   │ 回调 EndPaint / BitmapUpdate
   ▼
帧缓冲区 (Arc<Mutex<RgbaBuffer>>)   ← 双缓冲，避免撕裂
   │ 跨线程通知（tokio::sync::watch / crossbeam channel）
   ▼
egui 主线程：TextureHandle::set() 上传 → 绘制到 CentralPanel
```

要点：

- **不使用 FreeRDP 自带窗口**，只初始化客户端上下文并把绘制回调接管
- 输入注入：egui 的键盘/鼠标事件转换成 FreeRDP `InputEvent` 派发
- 缩放：窗口尺寸与远端分辨率对齐；`SmartSizing` 处理非整数倍

### 5.4 分辨率与缩放

**这是两个正交的能力，必须分开实现，不要混为一谈。**

| 概念        | 含义            | 影响远端 | 依赖          |
| --------- | ------------- | ---- | ----------- |
| **分辨率调整** | 改变远端桌面的实际分辨率  | 是    | `disp` 虚拟通道 |
| **画面缩放**  | 本地把收到的画面按比例显示 | 否    | 仅本地渲染       |

#### 5.4.1 分辨率调整

三种来源，统一走同一条路径：

| 来源   | 说明                                                                            |
| ---- | ----------------------------------------------------------------------------- |
| 预设   | 1024×768 / 1280×720 / 1366×768 / 1600×900 / 1920×1080 / 2560×1440 / 3840×2160 |
| 自定义  | 用户手填宽高，做上下限校验（320×240 ~ 8192×8192）                                            |
| 跟随窗口 | 窗口尺寸变化时自动同步（带防抖，避免拖拽过程中疯狂请求）                                                  |

**实现路径**（会话中动态改变）：

1. 连接设置开启 `FreeRDP_SupportDisplayControl = TRUE`，`disp` 通道已在构建中启用
2. 需要变更时，取 `DispClientContext`，调用 `SendMonitorLayout` 提交单显示器布局（宽、高、物理尺寸、方向、缩放倍率）
3. 服务端接受后重排桌面，客户端收到 `context->update->DesktopResize` 回调
4. 回调里 `gdi_resize` 重建主缓冲，后续帧即为新尺寸

约束与降级：

- 服务端不支持 Display Control（老版本 Windows 或组策略禁用）时，**只能通过断开重连改变分辨率**。UI 需明确区分这两种情况，不能静默失败
- 分辨率变更期间画面会短暂黑屏，属正常现象
- 远端分辨率上限受服务端显卡驱动与内存限制，`SendMonitorLayout` 失败时报可读错误

#### 5.4.2 画面缩放

本地渲染层的事，通过 egui 纹理绘制时的目标矩形与 UV 实现，缩放由 GPU 完成。

| 模式    | 行为                       |
| ----- | ------------------------ |
| 适应窗口  | 等比缩放铺满可用区域，可能留黑边         |
| 铺满    | 等比缩放并裁切，不留黑边（保持宽高比或拉伸可选） |
| 原始大小  | 1:1 显示，画面超出时提供滚动         |
| 自定义比例 | 25% – 400% 连续可调          |

**坐标反变换是必须处理的细节**：鼠标事件拿到的局部坐标要先除以缩放系数再派发到远端，否则缩放后鼠标位置会整体偏移。键盘事件不受影响。

```text
remote_x = (local_x - offset_x) / scale
remote_y = (local_y - offset_y) / scale
```

#### 5.4.3 HiDPI

macOS 的 Retina 屏幕上，egui 的逻辑点与物理像素不是 1:1。

- **跟随窗口按逻辑点请求远端分辨率**（2026-11-15 定案）：请求 1100×796
  这类逻辑尺寸，远端按 100% 渲染，本机再按设备像素（2x）铺满画布——
  文字视觉大小与本地界面一致。按物理像素请求（旧做法）会让远端渲一个
  两倍大的桌面，字只有十几物理像素，用户报「字太小」正是这个
- 缩放系数在物理像素空间计算，避免与 egui 的 `pixels_per_point` 互相干扰
- **远端 DPI 缩放改不了**（Windows Server 实测，四条路全死）：GCC 的
  `desktopScaleFactor` 确实编进包（`gcc.c:1511`）但服务端不兑现；
  disp 布局里的缩放字段被忽略；RDP 会话里 GUI 缩放滑块被禁用；注册表
  `LogPixels`+`Win8DpiScaling` 注销重登后仍无效。所以「清晰 + 字大」
  在 Server SKU 上不可能同时满足，逻辑点方案是唯一能让字变大的路
  （代价：2x 位图放大，略软但可读）。缩放下拉保留，在客户端 SKU 上
  可能生效，Server 上无害

#### 5.4.4 组合策略

分辨率和缩放可以叠加使用。推荐的两组实用组合：

| 场景               | 配置                                  |
| ---------------- | ----------------------------------- |
| 临时看一台机器，快速全屏     | 跟随窗口 + 适应窗口，远端分辨率随窗口变化              |
| 长期挂一个固定环境，只想看大一点 | 固定 1920×1080 + 自定义缩放 150%，远端分辨率恒定不变 |

### 5.5 剪贴板

- 启用 `cliprdr` 虚拟通道
- 注册 `ClipboardFileContents` 回调，远端内容进入本地剪贴板
- 本地内容变化 → `ClipboardVirtualChannelSend` 推送到远端
- **M4 只做文本双向**；文件传输留到后续版本

### 5.6 终端渲染

| 项  | 方案                                                          |
| -- | ----------------------------------------------------------- |
| 字体 | 内置 JetBrains Mono Nerd Font；设置页可加载用户系统字体（TTF/OTF）           |
| 字号 | 8–32 pt 连续可调，缩放即时生效并触发 PTY resize                           |
| 配色 | 内置 Dracula / Solarized Dark / Gruvbox / One Dark，支持自定义 TOML |
| 渲染 | 按字形缓存图集，只重绘脏行，避免全屏重排                                        |
| 光标 | 块状 / 竖线 / 下划线，可闪烁                                           |


### 5.7 存储与密钥

**数据库位置**（两平台统一走应用数据目录）：

| 平台      | 路径                                             |
| ------- | ---------------------------------------------- |
| macOS   | `~/Library/Application Support/Daisy/daisy.db` |
| Windows | `%APPDATA%\Daisy\daisy.db`                     |

**加密分两层**：

1. **SQLCipher 全库加密**——密钥为 32 字节随机值，经 HKDF 从主密钥派生
2. **敏感字段二次加密**——`secret_enc` 字段用 AES-256-GCM + 独立派生密钥，防止内存 dump 直接读明文

**KeyProvider 抽象**：

```rust
pub trait KeyProvider: Send + Sync {
    fn master_key(&self) -> Result<[u8; 32]>;
}

pub struct EmbeddedKey;      // 默认：代码内置混淆密钥
pub struct KeychainKey;      // 可选：macOS Keychain / Windows DPAPI
```

> **安全声明**：内置密钥本质是混淆，不是加密。任何持有二进制的人都可提取密钥并解密数据库。该方案仅用于提高门槛，不构成对本地攻击者的防护。需要真实安全性时切换到 `KeychainKey`。

### 5.8 数据模型

```sql
CREATE TABLE hosts (
  id           INTEGER PRIMARY KEY,
  name         TEXT    NOT NULL,
  protocol     TEXT    NOT NULL CHECK(protocol IN ('ssh','rdp')),
  host         TEXT    NOT NULL,
  port         INTEGER NOT NULL,
  username     TEXT,
  auth_method  TEXT    NOT NULL DEFAULT 'password'
                       CHECK(auth_method IN ('password','publickey')),
  secret_enc   BLOB,                              -- 密码，AES-256-GCM
  key_path     TEXT,                              -- SSH 私钥路径
  key_passphrase_enc BLOB,                        -- 私钥口令，AES-256-GCM
  proxy_id     INTEGER REFERENCES proxies(id) ON DELETE SET NULL,
  jump_host_id INTEGER REFERENCES hosts(id)   ON DELETE SET NULL,
  group_id     INTEGER REFERENCES groups(id)  ON DELETE SET NULL,
  resolution   TEXT,                              -- 'fit-window' | '1920x1080' | ...
  scale_mode   TEXT,                              -- 'fit' | 'fill' | 'actual' | 'custom'
  scale_factor REAL,                              -- scale_mode='custom' 时生效，0.25–4.0
  extra        TEXT,                              -- JSON，协议私有选项
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);

CREATE TABLE proxies (
  id         INTEGER PRIMARY KEY,
  name       TEXT    NOT NULL,
  kind       TEXT    NOT NULL CHECK(kind IN ('socks5','http')),
  host       TEXT    NOT NULL,
  port       INTEGER NOT NULL,
  username   TEXT,
  secret_enc BLOB
);

CREATE TABLE groups (
  id        INTEGER PRIMARY KEY,
  name      TEXT    NOT NULL,
  parent_id INTEGER REFERENCES groups(id) ON DELETE CASCADE
);

CREATE TABLE settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE known_hosts (
  host_key    TEXT PRIMARY KEY,
  fingerprint TEXT    NOT NULL,
  added_at    INTEGER NOT NULL
);
```

### 5.9 框架 API 备注

**egui / eframe 0.36 有破坏性变更**，网上流传的教程大多是旧写法，照抄编译不过：

| 旧写法（≤0.3x 常见示例）                                           | 0.36 的正确写法                                                                              |
| --------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `impl App { fn update(&mut self, ctx: &Context, frame) }` | `fn ui(&mut self, ui: &mut egui::Ui, frame)`；不做绘制的逻辑放 `fn logic(&mut self, ctx, frame)` |
| `CentralPanel::default().show(ctx, ..)`                   | `CentralPanel::default().show(ui, ..)` —— 接收 `&mut Ui` 而非 `&Context`                    |
| `TopBottomPanel::top(id)` / `SidePanel::left(id)`         | 统一成 `Panel::top(id)` / `Panel::left(id)`                                                |
| ——                                                        | `CentralPanel` **必须最后添加**                                                               |

---

### 5.10 alacritty_terminal 0.26 API 备注

这个 crate 的 API 与网上多数示例（基于 0.1x）差异很大，以下是实测确认的用法：

| 事项                  | 0.26 的实际写法                                                                                                                |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| 尺寸                  | **`SizeInfo` 已移除**。自己实现 `alacritty_terminal::grid::Dimensions`（`total_lines` / `screen_lines` / `columns`），传给 `Term::new` |
| 构造                  | `Term::new(config, &dimensions, event_proxy)`，`dimensions` 取引用                                                            |
| 喂字节                 | `Term<T>` 自己实现了 `vte::ansi::Handler`，所以直接 `Processor::advance(&mut term, bytes)`，不需要自己实现那个巨型 trait                        |
| 事件                  | 必须 `impl EventListener`，且 `clone` + 线程安全地收集事件                                                                             |
| **网格坐标 ≠ 视口坐标**     | 取单元格要用 `grid[Line(row - display_offset)][Column(col)]`。`display_iter()` 的坐标同样是网格坐标（负数表示回滚区）                               |
| `Event` 必须全量匹配      | 漏一个变体就编译不过。除了 `Title` / `Bell` / `PtyWrite`，还要处理 `ClipboardStore` / `ClipboardLoad`                                       |
| `ClipboardType` 未公开 | alacritty 只 `use` 了它而没有 `pub use`，**外部代码无法区分「剪贴板」与「主选区」**。macOS 上两者本就合一，按剪贴板处理                                            |
| 光标                  | 从 `term.renderable_content().cursor` 取，它已经处理了 vi 模式与宽字符占位                                                                 |
| 查询应答                | `Event::PtyWrite` 必须转发回 PTY，否则 TUI 程序对终端的查询拿不到回应                                                                          |

**设计决策：`daisy-term` 不把 alacritty 的类型泄漏出去。** 网格内容统一翻译成自己的  
`GridSnapshot` / `CellSnapshot` / `TermColor` / `CellFlags`。好处是渲染层不依赖解析器，  
换实现时不用改渲染代码，而且渲染逻辑可以脱离终端单测。

### 5.11 russh 0.64 API 备注

russh 的迭代很快，网上示例大多对不上。以下都是本项目实测确认过的。

| 事项 | 0.64 的实际写法 |
| --- | --- |
| 模块门控 | `client` / `server` 都**无条件可编译**，不需要额外 feature；但必须启用一个 crypto 后端（`ring` 或 `aws-lc-rs`），否则 `compile_error!` |
| 建连 | `client::connect_stream(config, stream, handler)` 可接管任意 `AsyncRead + AsyncWrite`——**这是走代理的关键入口** |
| 主机密钥回调 | `Handler::check_server_key(&PublicKeyOrCertificate)`，**默认实现一律拒绝**（返回 `Ok(false)`），必须自己覆写 |
| `PublicKeyOrCertificate` 路径 | 在 `russh::keys::PublicKeyOrCertificate`，不在 `russh::` 根上 |
| 公钥认证 | `authenticate_publickey(user, PrivateKeyWithHashAlg)`。哈希由 `PrivateKeyWithHashAlg::new(key, hash)` 决定：**`None` 会退化成 SHA-1 的 `ssh-rsa`**，这正是「兼容旧服务器」开关的实现点 |
| 查询服务端 RSA 能力 | `best_supported_rsa_hash() -> Result<Option<Option<HashAlg>>>`。外层 `None` = 未声明；内层 `None` = 只支持 SHA-1 |
| 通道拆分 | `Channel::split() -> (ChannelReadHalf, ChannelWriteHalf)`。**必须拆**：`tokio::select!` 里同时 `&mut` 读和 `&` 写会冲突 |
| 私钥格式 | `keys::decode_secret_key(pem, password)` 一次覆盖 OpenSSH / PKCS#1 / PKCS#8 / PuTTY PPK |
| `Config::default()` | 服务端默认 `methods` 已含 password 与 publickey；客户端 `inactivity_timeout` 默认 `None` |

**三个踩到的真坑（前两个已复现并修掉，第三个是真实主机验收才暴露的）**：

1. **`ssh_key::PublicKey` 的 `PartialEq` 包含 comment。** comment 只是字符串序列化的
   附注，**不进二进制传输**——认证请求里收到的公钥必然没有 comment。
   拿带 comment 的 `.pub` 去比会永远不相等。凡按 `authorized_keys` 做的比对，
   都必须只比 `key_data()`。

2. **服务端 `close()` 不能紧跟 `data()`。** russh 的服务端在 handler 返回后才把
   缓冲刷出去；在同一回调里紧跟着 `close`，客户端可能一个字节都收不到
   （实测连 `exit-status` 都等不到）。要关闭通道得放到回调返回之后再做。

3. **⚠️ `ChannelMsg::Eof` 不是结束信号——`exit-status` 在它之后才来。**

   实测真实 sshd（OpenSSH 9.9）在交互式 session 上的发送顺序是：

   ```text
   channel_eof            ← EOF
   channel_request "exit-status"
   channel_close
   ```

   `EOF` 的语义只是「对端不会再发数据」，**通道本身仍然开着**。
   若在 EOF 就结束读取循环，退出码会被整个丢掉（实测拿到 `-1`）。

   **真正的结束信号是 `CHANNEL_CLOSE`，或消息流返回 `None`。**

   > 这条是 S6-50 的真实主机验收才抓到的，本地测试服务端当时把顺序写反了
   > （先 `exit-status` 后 `eof`），于是 59 个用例全绿、真机上却挂。
   > 教训：**测试替身的报文顺序也必须照抄真实服务端**，否则测的是个假东西。

### 5.12 地址支持：域名 / IPv4 / IPv6

**需求：SSH 与 RDP 都必须支持 IP 地址、域名，以及 IPv6。**

两边的底层能力都不是我们实现的——`russh` 走我们的 `Dialer`，FreeRDP 自己解析。
Daisy 要做的是**统一入口规则**，避免同一个地址在两条路径上行为不一致。

| 层 | 支持情况 | 证据 |
| --- | --- | --- |
| SSH（`daisy-net::DirectDialer`） | 三种都支持，逐个地址尝试直到连上 | `dials_ipv4_literal` / `dials_ipv6_literal` / `dials_domain_name`；另有 `[::1]` 上跑完整远端 shell 的端到端用例 |
| RDP（FreeRDP） | 三种都支持，`getaddrinfo(AF_UNSPEC)` + 逐个尝试 | `spike/rdp_addr_probe.sh` 5 项地址层全过 + 真实主机出图 |
| 共用规则 | [`daisy_core::HostAddr`] / [`daisy_rdp::RdpTarget`] | 两侧解析规则来自同一份实现 |

**共同规则**（`daisy-core/src/addr.rs`，SSH 与 RDP 共用）：

- 域名转小写；IPv6 用标准压缩写法归一，因此 `2001:0db8::1` 与 `2001:db8::1`
  是同一个地址（否则「同一主机」的判重会失效）
- IPv6 允许 `[::1]` 与 `::1` 两种写法，对外交给底层时**一律不带方括号**
- 明显的输入错误提前拦下，而不是等一次 DNS 失败：
  `1.2.3.999` 会报「看起来是 IP 地址，但格式不正确」，`::1:22` 会报「必须用方括号」

**两个必须知道的实现细节**：

1. **`getaddrinfo` 不接受方括号。** 实测：把 `[::1]` 作为主机名传给 FreeRDP
   会直接解析失败（地址层探测里那一条「落到 none」就是证据）。
   而用户在界面里很可能填 `[::1]`（URL 惯例），所以入口处统一剥掉。
2. **端口不能拼进主机名。** FreeRDP 的 `FreeRDP_ServerPort` 是独立设置项，
   拼成 `[::1]:3389` 会让 `getaddrinfo` 二次解析失败。

**IPv6 优先**：两侧都提供显式开关，语义一致——`DirectDialer::with_prefer_ipv6`
对应 FreeRDP 的 `FreeRDP_PreferIPv6OverIPv4`。**默认都是关闭**，
沿用系统解析顺序（现代系统已按 RFC 6724 处理，双栈主机本来就会先试 IPv6）。

> `FreeRDP_IPv6Enabled` **不是输入项**，它由服务端返回的地址族推导
> （`info.c` 里 `settings->IPv6Enabled = (clientAddressFamily == ADDRESS_FAMILY_INET6)`），
> 客户端不该设置它。

**未完成的验证**：真实的 **RDP over IPv6** 没有跑过。本机所在网段
（192.168.10.0/24）经 en0 没有全局 IPv6，测试用的 Windows 机器是 VMware 虚机
（MAC 属 VMware OUI）且未启用 IPv6 / 未响应链路本地探测。RDP 的 IPv6 目前
**只验证到地址层**（解析正确 + TCP 建立），协议层留作 S8/S11 验收项；
**SSH 的 IPv6 已端到端验证**（在 `[::1]` 上完整跑通握手 + 认证 + shell + resize）。

### 5.13 代理隧道（SOCKS5 / HTTP CONNECT / 跳板机）

「怎么到达目标」在 S6 已经抽象成 [`daisy_net::Dialer`]。代理要做的只是**换个到达方式**，
所以 SOCKS5、HTTP CONNECT、SSH 跳板机都实现成 `Dialer`，与直连完全并列——
SSH 与 RDP 都不需要知道自己走的是哪种路径。

| 实现 | 位置 | 说明 |
| --- | --- | --- |
| `DirectDialer` | `daisy-net/src/dialer.rs` | 直连 |
| `ProxyDialer` + `ProxyEndpoint` | `daisy-net/src/tunnel.rs` | 统一代理抽象，内部再分 SOCKS5 / HTTP CONNECT |
| `LocalForward` | `daisy-net/src/forward.rs` | 本地端口桥接器，供 FreeRDP「落地」 |
| `JumpDialer` | `daisy-ssh/src/jump.rs` | 跳板机的 direct-tcpip 通道当传输层 |

**关键架构点**：

1. **`ProxyDialer` 套一层 `Dialer`**，而不是独立的 Tunnel 类型。「代理的代理」
   不需要额外代码（`inner` 换成另一个 `ProxyDialer` 即可）。
2. **FreeRDP 只认 TCP，所以 `LocalForward` 必须存在**。它在 `127.0.0.1:0` 起监听器，
   每个入站连接经 `Dialer` 转发到目标，FreeRDP 连本地端口即可。SSH 则不需要——
   它直接吃 `AsyncRead + AsyncWrite`。
3. **跳板机用 `direct-tcpip` 通道**（`russh::channel_open_direct_tcpip` →
   `into_stream`），包一层 newtype 满足 `AsyncStream`（孤儿规则不让直接 impl）。

**两个实测踩到并修掉的坑**：

1. **SOCKS5 的匿名认证竞态**。方法协商阶段若服务端选了「不需要认证」，客户端
   **不该再发凭据**——原实现 `if let Some(auth)` 无条件走认证子协商，会在服务端
   选匿名时多读 2 字节、把后续 CONNECT 响应读串位。修复：`negotiate_method` 返回
   「服务端是否要求认证」，据此决定是否认证。
2. **测试用 `Cursor<Vec<u8>>` 不能当双向流**。SOCKS5/CONNECT 是「写一段读一段」，
   `Cursor` 的写从 position 0 覆盖预置响应。改用自建 `MemStream`（读走响应、
   写进独立缓冲）。这是一个测试基建坑，值得单独记。

**代理凭据**：密码用 `Zeroizing` 包裹、`Debug` 脱敏，绝不进日志。域名目标
**不做本地解析**（按 ATYP=0x03 原样交给代理），内网域名只有代理那侧才解析得对。

**真实链路验收（S7-57）**：`ssh -D` 起的真实 SOCKS5 与 tinyproxy 的真实
HTTP CONNECT 都读到目标 banner；SSH 会话经 SOCKS5 全 7 项通过；经跳板机
`192.168.10.21` 的 direct-tcpip 通道成功 SSH 到目标并跑通命令。

### 5.14 终端选区与复制粘贴

终端（本地 shell 与 SSH 远端 shell 共用同一套视图）的文本选择与剪贴板。

| 操作 | 行为 |
| --- | --- |
| 按住左键拖动 | 按格划选，越过画面边界继续选（夹到最后一格 / 第 0 格） |
| 双击 | 选整词（alacritty `Semantic`，默认分隔符不含 `/`，所以路径整条选中） |
| 双击后继续拖 | **逐字符**增减（锚点沿用整词的左端，终点跟着指针一格一格走） |
| 三击 | 选整行；继续拖同样逐字符增减 |
| 单击 | 清掉选区 |
| 右键 | 弹出菜单：复制 / 粘贴 |
| `⌘C` / `⌘V` | 复制选区 / 粘贴剪贴板 |

**右键菜单的「粘贴」有两个来源**，这是产品明确要求的：

| 情况 | 贴什么 | 菜单文案 |
| --- | --- | --- |
| 有选区 | 选中的那段文本（把刚划出来的命令再执行一次） | 粘贴（选中内容） |
| 无选区 | 系统剪贴板 | 粘贴（剪贴板） |

菜单文案如实写出跳转结果——只写「粘贴」会让人以为永远是剪贴板。
想在有选区时贴剪贴板：点一下画面清掉选区，或用键盘 `⌘V`（键盘路径永远是剪贴板）。

**实现分工**：选区状态与取文本在 `daisy-term`（`TerminalGrid::start_selection` /
`update_selection` / `select_word` / `select_line` / `selection_text`，底层是
alacritty 的 `Selection`）；`daisy-app` 只管把指针位置换算成格坐标
（`terminal.rs::cell_at`）与剪贴板读写。

两个实测坑（都已写进代码注释）：

1. **拖动起点要用 `pointer.press_origin()`**。`drag_started()` 要等指针挪过阈值
   才为真，那一帧的 `interact_pointer_pos()` 已经是拖动后的位置，拿它当起点会
   吞掉最前面几格。
2. **`drag_started` 与 `dragged` 会在同一帧同时为真**。写成 `else if` 早退，
   选区就停在「起点 = 终点」，长度为 0，`selection_text()` 返回 `None`——
   表现为怎么拖都选不上。

**整词只在双击那一笔生效，拖动一律逐字符。** 这一点改过一次，值得记下来：
最初的实现是「双击后把 `Semantic` / `Lines` 语义留着不重建，只更新终点」，
借 alacritty 的 `to_range` 按词扩展。真机上用起来就是「拖一下跳一个词」，
想给选中的词后面补两个字符都做不到——用户明确否掉了这个手感。

现在的做法：`drag_started` 时**一律重建成 `Simple` 选区**，锚点按位置决定——
按在已有选区**里面**就取它的左上角（`SelectionBounds::start`），按在**外面**就取
按下那一格。于是「双击选一个词 → 按住往右拖」= 整词 + 逐字符延伸，
往回拖就是逐字符收缩。

## 6. 里程碑

阶段清单与验收标准。**详细步骤见 [STEPS.md](./STEPS.md)**（共 93 步 / 12 阶段）。

| 阶段              | 内容                                              | 验收标准                             |
| --------------- | ----------------------------------------------- | -------------------------------- |
| **M0** 环境与前置    | 工具链固定、构建依赖、仓库初始化、FreeRDP 源码就位                   | 两平台可通过 `rustup show` 复现工具链       |
| **M1** 存储层      | SQLCipher 建库、schema 迁移、`KeyProvider`、主机与代理 CRUD | 系统 `sqlite3` 打开 db 报加密错误；应用内读写正常 |
| **M2** 终端 + SSH | PTY、VTE 解析、egui 渲染；russh 密码与 RSA 双认证            | 两种认证方式均连通真实 Linux；`vim` 彩色与光标正确  |
| **M3** 代理隧道     | SOCKS5 / HTTP CONNECT、本地端口转发、ProxyJump          | SSH 经代理连通；转发出的本地端口可达             |
| **M4** RDP      | FreeRDP 库模式封装、帧渲染、输入注入、剪贴板、**分辨率调整与画面缩放**       | 连真实 Windows 完成五项交互；拖窗口远端分辨率跟随    |
| **M5** 会话管理 UI  | 主机列表、标签页、会话工具栏、主题                               | 保存主机一键重连免密；会话中可调分辨率与缩放           |
| **M6** 打包分发     | 图标、dmg、首次启动初始化、日志落盘                             | 干净机器安装即用                         |

**风险预研阶段（M4 前置，已单独完成）**：验证 FreeRDP 能否作为库集成。结论「继续 FreeRDP 路线」，详见 `spike/RESULT.md`。

**Windows 适配（S11，开发完成后的必经阶段）**：见 STEPS.md，不是可选项。

---

## 7. 风险登记

| #   | 风险                              | 等级    | 影响                                                                | 对策                                                                                                                  |
| --- | ------------------------------- | ----- | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| R1  | FreeRDP FFI 封装复杂度               | **高** | C 回调跨 FFI 边界、生命周期与线程安全                                            | 最小化 FFI 面：只包必要 API；帧数据经 channel 出 FFI 边界后即转 `RgbaBuffer` 所有权                                                        |
| R2  | Windows 上构建 FreeRDP             | **进行中**   | 依赖 CMake + OpenSSL + WinPR                                        | **2026-11-07 S11 开工**：`scripts/build-freerdp.ps1`（MSVC 静态库 + 静态 CRT，vcpkg 提供 OpenSSL/zlib）与 `crates/daisy-rdp/build.rs` 的 Windows 分支已写好；交叉 check 已覆盖到应用层。**仍缺真机**：库未在 Windows 上编译过，首次链接大概率要补系统库（见 R19）。`docs/DEVENV-WINDOWS.md`、`docs/PLATFORM-WINDOWS.md` |
| R3  | macOS 上 FreeRDP 依赖 X11/Cocoa 窗口 | 已排除   | 原本担心与 egui 窗口冲突                                                   | 已验证：用 `WITH_X11=OFF` + `WITH_CLIENT=OFF` 只构建库，不初始化自带窗口，冲突不存在                                                        |
| R4  | egui 终端高负载掉帧                    | 中     | 大量滚动输出时卡顿                                                         | 字形图集缓存 + 脏行重绘 + 输出批处理                                                                                               |
| R5  | 内置密钥可被提取                        | 中     | 本地数据库可被解密                                                         | 已确认接受；保留 `KeychainKey` 升级路径                                                                                         |
| R6  | 跨平台 PTY 行为差异                    | 低     | Windows ConPTY 转义序列略有差异                                           | 以 Windows Terminal 行为为基准做兼容测试                                                                                       |
| R7  | 老旧服务器仅支持 `ssh-rsa`(SHA-1)       | 低     | 新客户端默认拒绝该算法，无法连接                                                  | 提供"兼容旧服务器"开关显式允许 SHA-1 签名，UI 同步提示风险                                                                                 |
| R8  | 带口令的 RSA 私钥解析失败                 | 低     | 用户以为私钥损坏，实际是格式或口令问题                                               | 区分"格式不支持 / 口令错误 / 权限不足"三类错误分别提示                                                                                     |
| R9  | ~~OpenSSL 动态依赖未随包分发~~ **已消除** | ~~中~~ 已消除 | ~~macOS 产物依赖 `/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib`，换机器就崩~~ | **2026-10-13 确认消除**：`rusqlite` 走的 `bundled-sqlcipher-vendored-openssl` 是静态链接，`otool -L` 显示产物只依赖系统框架与 `/usr/lib`（FreeRDP 同样是静态库）。**且打包脚本 `scripts/build-macos.sh` 内置校验**：命中 `/opt/homebrew` 或 `/usr/local` 即中止打包——防止后续某个依赖悄悄退化成动态链接 |
| R10 | 服务端不支持 Display Control 通道       | 中     | 老版本 Windows 或组策略禁用时，会话中改不了分辨率，只能断开重连                              | 连接前探测能力，UI 明确区分「可动态调整」与「需重连」两种状态，不静默失败                                                                              |
| R11 | 缩放后的鼠标坐标映射错位                    | 中     | 缩放比例不为 1 时鼠标点哪都不对，功能不可用                                           | 统一在渲染层做反变换（`(local - offset) / scale`），并写单测覆盖 25%/100%/150%/400% 四档                                                 |
| R12 | HiDPI 下逻辑点与物理像素混淆               | 中     | Retina 屏请求到错误分辨率导致画面模糊或过小                                         | 跟随窗口按逻辑点请求、本机 2x 放大（2026-11-15 定案）；缩放系数统一在物理像素空间计算                                                                         |
| R13 | 拖拽窗口时分辨率请求风暴                    | 低     | 连续 `SendMonitorLayout` 打爆连接或卡住界面                                  | 加防抖（200–300 ms）+ 只在稳定尺寸上发起请求                                                                                        |
| R14 | russh 迭代快，升级时 API 破坏性变更           | 中     | 认证 / 通道层代码需要重写，回归成本高                                        | 用法与坑已固化到 §5.11 与本 crate 的单测；升级前先跑 `cargo test -p daisy-ssh`（51 个用例，含端到端握手）                            |
| R15 | ~~「只连过测试服务端，没连过真实 Linux」~~ **已闭合** | ~~高~~ 已消除 | ~~测试服务端跑在 macOS 上，覆盖不了真实 sshd 的行为差异~~ | **2026-10-12 在 `192.168.10.21`（CentOS Stream 9 / OpenSSH 9.9）上完成验收**：密码与 RSA 两种方式各 7/7 通过；主机密钥指纹与 `ssh-keyscan` 交叉核对一致；错误分类与「公钥被拒→回退密码」均在真机复现。**验收当场抓到一个本地测试掩盖的真 bug**（EOF 与 exit-status 的顺序），见 docs/ACCEPTANCE-S6.md。仍未覆盖：受限登录方式（`ForceCommand` / `Match` / 受限 shell）、带口令私钥的真实链路、老服务器的 SHA-1 路径 |
| R16 | ~~**RDP over IPv6 只验证到地址层**~~ **客户端侧已到握手层（真机待验）** | ~~中~~ **低** | ~~协议层没在 IPv6 上跑过~~ | **2026-11-07**：`daisy-rdp/tests/ipv6_transport.rs` 在 `::1` 与 `fe80::1%lo0` 上跑通 `getaddrinfo → TCP → TPKT → X.224 协商 → MCS Connect Initial`（断言到 BER `7F 65`）；整个应用连 `[::1]:3389` 的桩服务端同上；链路本地地址的 `%区域` 现在能正确传递。**仍缺**：画面与输入需要真正的 IPv6 RDP 服务端。**2026-11-11 复测**：测试机虚机确实没开 IPv6（`ping6 ff02::1%en0` 的应答里没有它，按其 MAC 推得的 `fe80::20c:29ff:fe3b:d184` 也 100% 丢包），本机网段亦无全局 IPv6；真机步骤见 `docs/PENDING-TESTS.md` P2 |
| R17 | ~~**RDP 证书校验被无条件关闭**~~ **已修复（真机待验）** | ~~**中**~~ 已消除 | ~~`pre_connect_trampoline` 硬开 `IgnoreCertificate`，同网段可被冒充且用户无感知~~ | **2026-11-07 按原方案实现**：`VerifyCertificateEx` / `VerifyChangedCertificateEx` 回调 + `rdp_certs` 表（迁移 v3），首连接受并记录、指纹变更拒绝；回调一律返回 2（仅本次会话），事实来源只有 Daisy 的库。`IgnoreCertificate` 改为显式 0（它在回调之前生效，不关就永远轮不到我们判）。单测含 trampoline 真实指针路径，见 `docs/ACCEPTANCE-S8.md`。**2026-11-11 真机验过**：`rdp_cert_probe` 三条判定全过（FirstSight `f0:a3:…:3b:5b` → Match → 假指纹被拒），GUI 首连把指纹写进 `rdp_certs`，二次连接判 Match 且不再提示。R17 关闭 |
| R24 | **文件剪贴板能力位可能反噬文本链路** | 中 | 文本链路靠「只宣告 `CB_USE_LONG_FORMAT_NAMES`」调通（第二十六轮：回声服务端 0x3E 后服务端改用锁协议，取数请求再也不来）。S10 文件剪贴板按规范必须宣告 `CB_STREAM_FILECLIP_ENABLED` + `CB_CAN_LOCK_CLIPDATA`，服务端可能对文本格式列表也发锁 | 已实现按规范宣告（能力集 0x02\|0x04\|0x10），锁的处理保持「保留数据不回话」。真机验证时文本与文件**分开验**、来回切；若文本死掉按报文日志定位（见 `docs/PENDING-TESTS.md` 第 5 节 C/D） |
| R25 | **文件剪贴板的内存上限** | 低 | 远端 → 本地的文件在内存里拼装（第一版取舍），单文件上限 512MB（`MAX_FILE_SIZE`），超过直接失败并 toast；不做流式落盘与断点续传 | 出现真实的大文件需求再做流式落盘；2GB 协议上限不宣（协议支持但内存不允许） |

| R18 | **文件剪贴板能力位可能反噬文本链路** | 中 | 文本链路靠「只宣告 `CB_USE_LONG_FORMAT_NAMES`」调通（第二十六轮：回声服务端 0x3E 后服务端改用锁协议，取数请求再也不来）。S10 文件剪贴板按规范必须宣告 `CB_STREAM_FILECLIP_ENABLED` + `CB_CAN_LOCK_CLIPDATA`，服务端可能对文本格式列表也发锁 | 已实现按规范宣告（能力集 0x02\|0x04\|0x10），锁的处理保持「保留数据不回话」。真机验证时文本与文件**分开验**、来回切；若文本死掉按报文日志定位（见 `docs/PENDING-TESTS.md` 第 5 节 C/D） |
| R19 | **文件剪贴板的内存上限** | 低 | 远端 → 本地的文件在内存里拼装（第一版取舍），单文件上限 512MB（`MAX_FILE_SIZE`），超过直接失败并 toast；不做流式落盘与断点续传 | 出现真实的大文件需求再做流式落盘；2GB 协议上限不宣（协议支持但内存不允许） || R18 | ~~**FreeRDP 以 `WITH_VERBOSE_WINPR_ASSERT=ON` 构建**~~ **已处理** | ~~低~~ 已消除 | ~~runtime-check 拖慢画面刷新~~ | **2026-11-07**：`scripts/build-freerdp.sh` 加 `-DWITH_VERBOSE_WINPR_ASSERT=OFF` 并重建静态库；实连日志里的 `[runtime-check] ... might slow down the application` 已消失 |
| R19 | **FreeRDP 首次 MSVC 链接大概率缺系统库** | 中 | `unresolved external symbol` 成串出现，Windows 构建卡在链接 | 库清单集中在 `crates/daisy-rdp/build.rs::configure_windows` 一处（23 个 Win32 库，按用途分组注释），按报错逐个补；**不改业务代码**——缺的是链接参数不是 Rust 代码 |
| R20 | DPAPI 与登录方式耦合 | 中 | 域账户、服务账户、漫游配置文件下 `CryptUnprotectData` 行为可能不同，解不开就打不开库 | 三条退路已排：`key.bin` 在且解不开 → 硬报错并给出可执行提示（旧数据本来也救不回）；无 `key.bin` 但有旧库 → 走内置密钥；两者都无 → 生成随机密钥，DPAPI 不可用时退回内置密钥且**不写 `key.bin`**（下次还能重试） |
| R21 | ConPTY 的 UTF-8 假设未验证 | 中 | 简中 Windows 默认控制台代码页 936，中文输出可能乱码 | 已默认 `[Console]::OutputEncoding=UTF8`；`DAISY_SHELL` 可整体替换 shell，真机不行时改用 `chcp 65001` 方案 |
| R22 | NSimSun 在部分精简版 Windows 上缺失 | 低 | 终端中文回落比例字体，列对齐变差 | `monospace_candidates()` 返回空表时自动回落，只是对齐差，不缺字 |
| R23 | `windows-sys` 版本固定在 0.59 | 低 | 未来升级可能与传递依赖打架 | 与该 crate 树里已有的 0.59 同版本，不额外拉新树；只用于 DPAPI 两个函数 |
| R26 | **`GCC_SCALE ≠ 100` 是否毒化 disp 布局：平台差异未复验** | 低 | 若在不明确认的平台上成立，填非 100 会让之后所有 `SendMonitorLayout` 静默失效，动态分辨率整条死掉 | **2026-12-12 在 Win10 19044 复验：不成立**——150 下 1280×800 → 1024×768 → 1280×800 来回都生效（截图尺寸为判据）；同轮还确认桌面版同样不兑现 `desktopScaleFactor`（三组 `AppliedDPI` 均 96，已排除未发送/策略/capability/物理尺寸四种可能）。**Server 2019 的原始观察仍未复验**（生产机禁止扰动），故代码继续填 100、注释加平台限定。复验条件与步骤见 `docs/PENDING-TESTS.md` 的 2026-12-12 节「挂账」段 |

---

## 8. 编码约定

- `cargo clippy --all-targets -- -D warnings` 必须零警告
- `cargo fmt` 统一格式，CI 校验
- 库 crate 用 `thiserror` 定义错误枚举，应用层用 `anyhow` 聚合
- 不使用 `unwrap()` / `expect()` 于运行路径（测试与初始化构造除外）
- 日志统一 `tracing`，级别 `error / warn / info / debug / trace`
- 每个 crate 提供最小可运行的集成测试
- 提交前跑通：`cargo test` + `cargo clippy`，以及 `scripts/check.sh` 全套

### 8.1 跨平台开发纪律（重要）

**开发阶段在 macOS 上跑，但代码从第一天就要按双平台写。** Windows 适配是开发完成后的必经阶段（见 STEPS.md 的 S11），下面是避免到时候变成重写而不是适配的硬性要求：

| #   | 纪律                                                                  | 理由                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| --- | ------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| D1  | **每个阶段结束执行 `cargo check --target x86_64-pc-windows-msvc`**          | 只需编译不需链接，macOS 上就能跑。能提前拦截大部分平台相关编译错误，成本几秒钟                                                                                                                                                                                                                                                                                                                                                                                                                     |
| D1b | ~~**例外：带原生 C 依赖的 crate 交叉 check 只能做「浅」检查，甚至是做不了**~~ **2026-11-07 已推翻** | 当年实测三条死路：① `daisy-rdp` 的 bindgen 要按目标平台解析系统头，缺 Windows SDK；② `daisy-store` 的 vendored OpenSSL 要用宿主 perl 给 `VC-WIN64A` 配置；③ `daisy-ssh` 的 `ring` 要为目标平台编 C，缺 `assert.h`。**现在的做法**（`scripts/check-windows.sh` + `scripts/cc-stub.sh`）：桩编译器建空 `.o`/`.a` 让构建脚本走完（`cargo check` 不链接，产物没人读），`-E` 预处理转交宿主 clang 让 openssl 能认版本，假 OpenSSL 目录只借头文件；`daisy-rdp` 交叉时复用宿主上一次真实生成的绑定做类型检查。**结果：全工作区（含 `--all-targets`）在 Windows 目标下 check 与 clippy 双零**。边界：产物不能链接、不能运行；RDP 的 Windows 真实签名以真机构建为准 |
| D2  | 所有路径走 `dirs` / `directories` crate，**不拼接 `/`，不硬编码 `~/Library/...`** | Windows 用 `%APPDATA%`，路径分隔符也不同                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| D3  | 平台差异代码必须收敛到明确的位置，不在业务逻辑里散落 `cfg(target_os)`                         | 差异点：`daisy-term` 的 PTY 层、`daisy-rdp` 的链接层、`daisy-store` 的路径层、`KeyProvider` 实现                                                                                                                                                                                                                                                                                                                                                                                  |
| D4  | `build.rs` 里的链接配置按 `CARGO_CFG_TARGET_OS` 分支，不写死 macOS 框架            | Windows 不需要 CoreFoundation/Security 那六个框架，需要的是 WinPR 的系统库                                                                                                                                                                                                                                                                                                                                                                                                      |
| D5  | 不直接调 `fork` / POSIX API，进程创建一律走 `portable-pty`                      | Windows 是 ConPTY，没有 fork                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| D6  | 不依赖 macOS 专有 API（Keychain、Security.framework）于核心路径                  | 这些只允许出现在 `KeychainKey` 这种可选实现里                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| D7  | `OPENSSL` 等第三方 C 依赖的链接方式，从一开始就用静态优先                                 | 避免 macOS 上动态依赖、Windows 上又要重来一遍（对应 R9）                                                                                                                                                                                                                                                                                                                                                                                                                          |
| D8  | UI 不做 macOS 尺寸/字体的硬编码假设                                             | egui 本身跨平台，但字号、DPI 缩放要留余量                                                                                                                                                                                                                                                                                                                                                                                                                                      |

> D1 是其中性价比最高的一条。不要等到 S11 才发现代码里到处是 `#[cfg(target_os = "macos")]` 之外的隐式假设。

## 9. 待定问题

| #  | 问题                        | 需要谁决定 |
| -- | ------------------------- | ----- |
| Q1 | RDP 是否需要多显示器支持            | 产品    |
| Q2 | SSH 是否需要 SFTP 文件传输面板      | 产品    |
| Q3 | 是否需要端口转发规则的可视化管理（隧道列表 UI） | 产品    |
| Q4 | 是否内置自动更新                  | 产品    |
| Q5 | 是否需要会话录制 / 键盘日志           | 产品    |
