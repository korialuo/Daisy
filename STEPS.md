# Daisy 开发步骤

> 配套文档：[PLAN.md](./PLAN.md)
> 版本：v1.7 · 2026-10-13
> 状态：**进行中**
>
> **当前进度**：**S0–S7 全部完成；S8 完成 58–62 + 64b/64c**（FFI/RAII/trampoline、连接与事件泵、帧序号与像素转换、画面显示、键鼠输入、画面缩放、地址层）——RDP 已在真实 Windows Server（`192.168.10.20`）上跑通「连接 → NLA → PostConnect → 帧回调 → 界面出图 → 键鼠可控 → 自绘 Windows 光标 → 剪贴板双向」，光标部分经用户验证通过。**S9 界面与会话管理已闭合**（仅剩随 RDP 收尾的会话工具栏）——**SSH 已在界面中闭环**（加密库 → 主机列表 → 连接 → 远端 shell 渲染），并在真实主机 `192.168.10.21` 上验证通过；**主机分组树、标签页拖拽重排、全局 toast 浮层**均已落地。**S10 完成 75–79**（图标、日志落盘、macOS 打包、首次启动自愈、README）。**S8 已做 64 / 64d / 65**（分辨率动态调整、IPv6 客户端侧、证书指纹与错误文案）；**待做 66**（S8 真机验收）；63 剪贴板已完成并真机验证。
>
> **地址支持（G1–G3）已落地**：SSH 端到端验证了域名 / IPv4 / IPv6（含在 `[::1]` 上跑完整 shell）；RDP 地址层 5 项探测全过 + 真实主机 IPv4 出图，协议层 IPv6 待补（R16）。
>
> **平台策略**：**开发阶段只用 macOS**；**Windows 适配是开发完成后的必经阶段（S11），不是可选项**。开发期不搭 Windows 环境，但代码从第一天就按双平台写（见 PLAN.md 8.1 跨平台开发纪律）。

---

## 0. 说明

本文把 PLAN.md 的 M0–M6 拆成可逐条勾选的执行步骤，共 **93 步**，分 12 个阶段（S0 准备 + S1 预研 + S2–S10 macOS 开发 + S11 Windows 适配）。

**统一完成定义（DoD）**——每一步默认都要满足：

1. `cargo clippy --all-targets -- -D warnings` 零警告
2. `cargo fmt` 已跑过
3. 有对应的最小验证（单测 / 手动跑通 / 可复现命令）
4. 不引入新的 `unwrap()` / `expect()` 于运行路径
5. 涉及 Rust 代码时，`cargo check --target x86_64-pc-windows-msvc` 通过（只编译不链接，提前拦截平台相关错误）。**例外**：带原生 C 依赖的 crate 做不了（`daisy-rdp` 的 bindgen、`daisy-store` 的 vendored OpenSSL、`daisy-ssh` 的 ring），其 Windows 兼容性归 S11 验证（见 PLAN.md 8.1 的 D1b，以及 `scripts/check.sh` 里的排除列表）

**全局能力要求（贯穿 S6 与 S8）**——两条协议路径都必须满足：

| # | 要求 | 落点 | 现状 |
|---|---|---|---|
| G1 | **地址支持域名、IPv4、IPv6** | 共用 `daisy-core::HostAddr`；SSH 经 `daisy-net::TargetAddr`，RDP 经 `daisy-rdp::RdpTarget` | SSH 已端到端验证（含 `[::1]` 上完整 shell）；RDP 已验证到地址层 + 真实主机 IPv4 出图，**协议层 IPv6 待补**（见 PLAN.md R16） |
| G2 | IPv6 可显式优先 | `DirectDialer::with_prefer_ipv6` ↔ `FreeRDP_PreferIPv6OverIPv4`，默认关闭 | 已实现并测 |
| G3 | 地址写法错误要提前给出可读提示 | 入口校验，不等 DNS 失败 | 已实现并测 |

**关键路径**：`S0 → S1 → S2 → S3 → S4 → S6 → S8 → S9 → S10 → S11`

**可并行**：S5（终端）与 S6（SSH）可交叉；S7（代理）独立于 S5/S8；S9（界面）可在 S4 完成后随时插入。

**外部阻塞项**（需要你提前准备）：

| # | 阻塞项 | 影响步骤 |
|---|---|---|
| B1 | ~~一台可连接的 Linux 主机（SSH 密码 + RSA 两种方式）~~ **已就绪** | S6-50 已完成，S7 继续使用 |
| B2 | ~~一台可连接的 Windows 主机（开远程桌面）~~ **已就绪** | S1-6 已完成，S8 继续使用 |
| B3 | Windows 构建环境（VS Build Tools + CMake + vcpkg + Strawberry Perl + NASM） | S11 全部 |

> B3 在开发阶段不需要，但 **S11 必须准备**。加 Perl 和 NASM 是因为 Windows 上编译 vendored OpenSSL（SQLCipher 依赖）需要它们。
> B1 已就绪：`192.168.10.21`（CentOS Stream 9 / OpenSSH 9.9），S6-50 已用密码与 RSA 两种方式各 7/7 通过，详见 [docs/ACCEPTANCE-S6.md](./docs/ACCEPTANCE-S6.md)。

---

## S0 · 环境与前置准备

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 1 | 安装并固定 Rust 工具链到 **1.99.0**，新增 `aarch64-apple-darwin`、`x86_64-apple-darwin` target | `rust-toolchain.toml` | `rustc --version` 输出 1.99.0 |
| 2 | 校验本机构建依赖：`cmake`、`git`、`pkg-config`、`perl` | 一份依赖清单记录 | 各命令 `--version` 可执行 |
| 3 | 初始化 git 仓库与 `.gitignore`（target、db、密钥文件、日志） | `.gitignore` | `git status` 干净 |
| 4 | 用固定版本脚本拉取 FreeRDP 3.32.1 源码到 `vendor/freerdp`（不用 submodule，直连 GitHub 克隆过慢） | `scripts/fetch-freerdp.sh` + 源码就位 | SHA256 校验通过，目录含 `CMakeLists.txt` |

---

## S1 · 风险预研（关键，必须先做）

> 这一步的结果决定项目能否按计划推进。**不通过就不要往下走。**

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 5 | CMake 构建 FreeRDP 静态库（macOS arm64，静态链接，关闭 X11/Cocoa client，只保留 libfreerdp + winpr + 必要通道） | `scripts/build-freerdp.sh` + 静态库 + 头文件 | 链接成功、无缺失符号 |
| 6 | 写一个纯 C 最小 demo：初始化 client context → 连 Windows → 回调里拿到首帧 bitmap | `spike/freerdp_c/main.c` | 能存出一张 PNG |
| 7 | 用 `bindgen` 生成 Rust 绑定，写 Rust 版最小 demo 跑通同样的流程 | `spike/freerdp_rs/` | Rust 侧跑出 PNG |
| 8 | 记录结论：构建耗时、踩坑点、绑定可行性判断 | `spike/RESULT.md` | 明确「继续 FreeRDP」或「退回 ironrdp」 |

---

## S2 · 工作区脚手架

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 9 | 建 workspace `Cargo.toml` 与 7 个 crate 骨架（`spike/`、`vendor/` 排除在外） | 目录结构 | `cargo build --workspace` 全通 |
| 10 | 统一依赖版本到 workspace `[workspace.dependencies]`；未启用的依赖也先锁版本 | 版本集中管理 | 版本表完整，无重复版本冲突 |
| 11 | `rustfmt.toml`、`.editorconfig` | 格式配置 | `cargo fmt --check` 通过 |
| 12 | egui 空壳窗口，macOS 可运行 | `daisy-app/src/main.rs` | 窗口能启动并正常退出（用 `DAISY_SMOKE_MS` 自动关闭验证） |
| 13 | 本地质量门脚本 + CI（开发期仅 macOS；Windows job 在 S11 启用） | `scripts/check.sh`、`.github/workflows/ci.yml` | `scripts/check.sh` 全部通过 |

---

## S3 · 领域模型与配置

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 14 | 定义 `Host` / `Proxy` / `Group` / `Protocol` / `AuthMethod` 等类型 | `daisy-core/src/model.rs` | 单测：serde 往返一致 |
| 15 | 定义 `AuthMethod` 枚举：`Password` / `PublicKey(Rsa)` | 同上 | 单测覆盖 |
| 16 | 应用配置目录定位与 `AppConfig`（toml 读写） | `daisy-core/src/config.rs` | 单测：写→读一致 |
| 17 | 跨模块事件总线 | `daisy-core/src/event.rs` | 单测：发布订阅可达 |
| 18 | `KeyProvider` trait + `EmbeddedKey` 骨架 | `daisy-core/src/key.rs` | 编译通过、返回 32 字节 |

---

## S4 · 存储层（SQLCipher）

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 19 | 验证 `rusqlite` + `bundled-sqlcipher-vendored-openssl` 两平台可编译 | 构建通过 | 两平台 `cargo build -p daisy-store` |
| 20 | 数据库路径解析（macOS / Windows 各一套）与首次建库 | `daisy-store/src/path.rs` | 单测：路径符合预期 |
| 21 | 建表 DDL（hosts / proxies / groups / settings / known_hosts） | `migrations/001_init.sql` | 表结构与 PLAN 一致 |
| 22 | 基于 `PRAGMA user_version` 的迁移框架 | `daisy-store/src/migrate.rs` | 单测：重复执行幂等 |
| 23 | 主密钥 → HKDF 派生 → SQLCipher `PRAGMA key` | `daisy-store/src/crypto.rs` | 建库成功且可重开 |
| 24 | 字段级 AES-256-GCM 加解密（密码、私钥口令） | 同上 | 单测：加密结果随机、解密还原 |
| 25 | `Host` CRUD（含认证方式、代理、跳板机、分组） | `daisy-store/src/hosts.rs` | 单测：全字段往返 |
| 26 | `Proxy` / `Group` CRUD | `daisy-store/src/proxy.rs`、`group.rs` | 单测：全字段往返 |
| 27 | `known_hosts` 读写 | `daisy-store/src/known_hosts.rs` | 单测：写入后命中 |
| 28 | **S4 验收** | — | 系统 `sqlite3` 打开 db 报加密错误；应用内读写正常 |

---

## S5 · 本地终端渲染

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 29 | `portable-pty` 拉起本地 shell（zsh / PowerShell） | `daisy-term/src/pty.rs` | 能读到 shell 输出 |
| 30 | 双向读写线程 + 字节流通道 | 同上 | 输入 `ls` 有输出 |
| 31 | 接入 `alacritty_terminal`，解析 ANSI 序列维护网格 | `daisy-term/src/term.rs` | 单测：典型转义序列解析正确 |
| 32 | egui 渲染后端：字形图集缓存 | `daisy-term/src/render.rs` | 屏幕出字、无重影 |
| 33 | 真彩色与文本属性（粗体/斜体/下划线/反显） | 同上 | `printf` 256 色测试图正确 |
| 34 | 光标绘制（块/竖线/下划线、闪烁） | 同上 | 视觉验证 |
| 35 | 键盘输入编码（Ctrl / Alt / Esc / 功能键 / 方向键） | `daisy-term/src/input.rs` | `vim`、`htop` 可用 |
| 36 | 选区、复制粘贴、滚动回看 | 同上 | 手动验证 |
| 36b | **选区与复制粘贴做实**（拖动 / 双击选词 / 三击选行，拖动一律逐字符；右键菜单复制粘贴；`⌘C` `⌘V`） | `daisy-app/src/terminal.rs`、`daisy-term/src/term.rs` | ✅ 2026-11-07：合成 egui 指针事件驱动整条拖动链路。设计见 PLAN §5.14 |
| 37 | 窗口 resize → PTY resize | 同上 | `stty size` 跟随变化 |
| 38 | 脏行重绘优化 | 同上 | 大流量输出不掉帧 |

---

## S6 · SSH 会话

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 39 | `daisy-net` 连接抽象（先只做直连 TCP dialer） | `daisy-net/src/dialer.rs` | 单测：连本地端口 |
| 40 | `russh` 建连 + 主机密钥校验（对接 `known_hosts` 表） | `daisy-ssh/src/session.rs` | 首次连接提示指纹并可保存 |
| 41 | **密码认证**：解密密码 → `Auth::Password` | 同上 | 连真实 Linux 成功（B1） |
| 42 | **RSA 私钥认证**：读取私钥文件、识别 PKCS#1 / PKCS#8 / OpenSSH 格式 | `daisy-ssh/src/key.rs` | 单测：三种格式各解析一份 |
| 43 | **带口令私钥**支持（口令解密存储 + 加载） | 同上 | 连真实主机成功 |
| 44 | 签名算法协商白名单 + 「兼容旧服务器」开关（允许 `ssh-rsa`） | 同上 | 对老服务器分别开/关验证 |
| 45 | 认证顺序与失败回退（publickey → password） | 同上 | 两种失败路径可复现 |
| 46 | 错误分类提示：密码错 / 密钥被拒 / 算法不匹配 | 同上 | 三类错误各触发一次 |
| 47 | 远端 PTY 请求 + shell，字节流桥接到 `daisy-term` | `daisy-ssh/src/channel.rs` | 远端 shell 交互正常 |
| 48 | 远端窗口 resize 通知 | 同上 | 远端 `stty size` 跟随 |
| 49 | 断线检测与状态上报 | 同上 | 拔网线后 UI 状态正确 |
| 50 | **S6 验收** | — | 密码与 RSA 两种方式均连通真实 Linux |

> **进度**：**39–50 全部完成**。
>
> 验证分两层：
>
> 1. **开发期（无真实主机）** —— 用 `russh` 的 server 端在 `127.0.0.1` 起了一个
>    **进程内真 SSH 服务**（`daisy-ssh/src/test_server.rs`）：真握手、真密码与公钥认证、
>    真 PTY 请求、真窗口尺寸调整。daisy-ssh 的 59 个用例里有一半走这条链路。
> 2. **S6-50（真实主机）** —— `192.168.10.21`（CentOS Stream 9 / OpenSSH 9.9），
>    密码与 RSA 两种方式**各 7/7 通过**；主机密钥指纹与 `ssh-keyscan` 交叉核对一致；
>    三类错误分类与「公钥被拒→回退密码」都在真机上复现验证。
>    完整记录见 [docs/ACCEPTANCE-S6.md](./docs/ACCEPTANCE-S6.md)。
>
> ⚠️ **真实主机验收抓到一个本地测试掩盖的 bug**：真实 sshd 的顺序是
> `EOF → exit-status → CLOSE`，**退出状态在 EOF 之后**；原实现在 EOF 就退出，
> 把退出码丢成 `-1`。本地测试服务端当时把顺序写反了，所以 59 个用例全绿也没发现。
> 已修复，并把测试服务端改成照抄真实顺序。

---

## S7 · 代理隧道

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 51 | SOCKS5 客户端（含用户名密码认证） | `daisy-net/src/socks5.rs` | 单测 + 连真实 SOCKS5 |
| 52 | HTTP CONNECT 客户端（含 Basic 认证） | `daisy-net/src/http_proxy.rs` | 同上 |
| 53 | 统一 `Tunnel` 抽象，SSH 接入 | `daisy-net/src/tunnel.rs` | SSH 经代理连通 |
| 54 | `LocalForward` 本地端口桥接器（绑定 `127.0.0.1:0`） | `daisy-net/src/forward.rs` | 本地端口 `curl` 可达 |
| 55 | SSH `ProxyJump` 跳板机 | `daisy-ssh/src/jump.rs` | 经跳板机连通内网主机 |
| 56 | 代理失败的可读错误提示 | 同上 | 三类失败各触发一次 |
| 57 | **S7 验收** | — | 全链路经 SOCKS5 打通 |

---

## S8 · RDP（独立阶段，风险最高）

> **进度**：58–62、**63**、**64**、64b、64c 完成并**真机验证通过**；**64d / 65 / 66 待做**。
> 验收记录见 [docs/ACCEPTANCE-S8.md](docs/ACCEPTANCE-S8.md)，
> 光标解码的取证与踩坑见 [docs/CURSOR-EVIDENCE.md](docs/CURSOR-EVIDENCE.md)。
>
> **61 画面显示**：帧序号（跳过重复上传）+ XRGB32→RGBA 转换 + RDP 会话专用线程
> + 画面视图 + 标签页集成。真实 Windows Server 上跑通
> 连接 → NLA 认证 → PostConnect → 帧回调 → 画面显示在 Daisy 窗口内。
>
> **62 键鼠输入**：扫描码表（宏生成，与枚举不可能走散）、扩展位、指针/滚轮标志、
> 会话输入通道、鼠标坐标反变换。`Win+R` 弹出「运行」对话框、点击命中按钮正中。
>
> **64b 画面缩放**：适应窗口 / 铺满 / 原始大小 / 自定义 25%–400%，四档逐一截图核对，
> 换档后坐标反变换仍准。
>
> **Windows 光标自绘**（已完成，用户验证通过）：服务端独立下发位图，本地解码后贴到
> 画面上。踩了四个坑，都记在 `docs/CURSOR-EVIDENCE.md`：
> ① 彩色掩码自下而上（1bpp 自上而下）；② 行长补 2 字节不是 4；
> ③ **32bpp 的 `AND=1` 不是一律透明**；④ **`AND=1` 有第四档「反色」**——
> 工字形光标整个靠它画，写成透明会让光标彻底消失。
> 另外两条都不是解码问题：形状走覆盖式槽（形状是状态，丢一次切换就永远停在
> 错的光标上），以及指针移出画面时不画远端光标、让本机光标回来。
>
> 两条与 FreeRDP 打交道的约束（写代码时别绕开）：
> 1. `RdpClient` 持有裸指针、**不是 `Send`**，连接与事件泵必须在同一线程——
>    所以有专用线程 + 通道那套（`rdp_session.rs`）。帧通道容量为 1（最新覆盖），
>    状态通道无界（一条都不能丢）。
>    **光标又与帧不同**：它也是「最新覆盖」语义，但**不能丢**，所以走
>    `CursorSlot`（`Mutex<Option<..>>`）而不是通道。
> 2. 画面是位图，**没有配色与字号概念**——标签页内容因此抽象成 `TabContent` 枚举
>    （终端 / RDP），外观设置只作用于终端。
>
> **这一轮抓到的真 bug**：`PIXEL_FORMAT_XRGB32` 被手写成 `0x00000000`（恰是
> `PIXEL_FORMAT_NONE`），导致 `gdi_init` 判成 UNKNOWN、PostConnect 直接失败。
> 因为报错表象像"认证问题"，一直被凭据失效掩盖——换到有效凭据后才暴露。
> 现按头文件宏复刻计算并加单测钉住。
>
### 63 剪贴板 —— **CF_LOCALE 缺失，数据落不了地**（第十八轮）

> ✅ **最终修复点**。用户判据：「**右键菜单里粘贴按钮是灰的**」
> ⇒ Windows 剪贴板里根本没有文本 —— 数据从头到尾没落地。

**根因一：格式列表缺 `CF_LOCALE`（Windows 硬性要求）**

Windows 剪贴板约定：Unicode 文本必须与 `CF_LOCALE` **成对**出现。
缺了它 `SetClipboardData(CF_UNICODETEXT)` 直接**失败**，内容进不去，
症状就是右键「粘贴」永远灰着。

而我们一直只上报 `CF_UNICODETEXT` 一种格式。现按 mstsc 行为上报三种，
Locale 放第一个：`CF_LOCALE` → `CF_UNICODETEXT` → `CF_TEXT`。

**根因二：回退第十一轮无依据的 `CB_RESPONSE_OK`**

第十一轮给 `CB_FORMAT_DATA_RESPONSE` 的 msgFlags 加了 `CB_RESPONSE_OK`，
理由只是「规范这么说」，**没有验证依据**。而它在协议里
出现在 `CB_FORMAT_LIST_RESPONSE` 上，用在数据响应里语义不对 ——
服务端很可能判定响应无效而丢弃内容。现改回 0。

## 十八轮总复盘

**我验证的全部是「报文发出去了」，不是「数据落地了」：**

| 检查项 | 结果 |
|---|---|
| 报文顺序 | ✓ 对 |
| 回执 CB_RESPONSE_OK | ✓ 收到 |
| 锁回调 | ✓ 注册并执行 |
| 字节数 | ✓ 精确 |
| **Windows 剪贴板里有没有东西** | ✗ **从没验证过** |

**用户从第一轮起就在给判据，我却一直只看自己的观测指标：**

- 「mac 按 cmd+c，windows 里按 ctrl+v」→ 两步路径都测了
- 「像是丢掉了 ctrl 键」→ 直接指向修饰键时序
- 「粘贴按钮是灰的」→ **直接指出数据没落地**

> **验收标准必须是「用户可见的效果」，不是「协议层看起来正确」。**
> 我把「服务端确认收到」当成了「功能可用」，
> 中间隔了十八轮才发现两者完全脱节。

**方法论（长期有效）**：遇到「远端行为不符合预期」时，
第一件事是找一个**用户可见的客观判据**（菜单项是否可用、内容是否出现），
而不是在协议日志里找「哪一步没走到」——后者只能证明报文发出去了，
证明不了效果。

**完整轨迹**：1 掩码为0 → 2 文本被取走 → 3 语义错（按键才同步）
→ 4 误报 → 5 猜 dataLen → 6 CAPS+锁回调 → 7 双向未分离
→ 8 漏 Format List Response → 9 只做可观测化 → 10 覆盖了发送函数
→ 11~13 猜测期（CB_RESPONSE_OK 等）→ 14 焦点门控
→ 15 按键级兜底 → 16 组合键太密 → 17 间隔是假的（pump 不阻塞）
→ **18 CF_LOCALE 缺失**

> 🎉 **真机验证通过，两个方向都通了。**
> ```
> ClientFormatDataRequest(0x0000000d [CF_UNICODETEXT])
> ServerFormatDataResponse: msgFlags=0x00000001, dataLen=18
> [探针] ✅ 取回远端剪贴板："aaataaaa"    ← 内容真的从 Windows 传回来了
> ```

**根因：我把 FreeRDP 的「发送函数」当成了接收回调。**

`CliprdrClientContext.ClientFormatDataRequest` 名字像回调，实际是
FreeRDP 提供的**发送 `CB_FORMAT_DATA_REQUEST` 报文的函数**
（`VirtualChannelEntryEx` 里指向 `cliprdr_client_format_data_request`）。
我在 `install_callbacks` 里把它顶成了自己的处理器——
那个处理器只往 `remote` 存东西，**一包都不发**。

**为什么难查三轮**：格式列表正常、服务端广播正常、锁回调正常；
我加的日志还打印 `rc=0`（看起来像成功，其实那是我的函数的返回值）。
唯一破绽是 FreeRDP 侧的 `cliprdr_client_format_data_request` 日志**从不出现**，
而门控的 WARN 也不出现（压根没走到那一步）。

**顺带修的两处**：
1. **不能在回调里直接发报文** —— 服务端广播回调返回后 FreeRDP 立刻释放
   它给的格式列表内存。改为回调里只记账（`pending_request`），
   帧循环的 `flush_outgoing` 里再发。
2. **`wants_data` 分支角色搞反** —— 服务端发带
   `CB_LOCK_CLIPDATA_SUCCEEDED` 的锁是「来取数据」，
   我原先回空响应，正确做法是发 `FormatDataRequest`。

**回归测试** `must_not_override_client_format_data_request`：
这类 bug 运行时才暴露，单测覆盖不了，但可以把「不能覆盖」钉死。

**方法论（最贵的一条）**：
> **回调字段要先分清「入」还是「出」。**
> `Server*` 前缀 = 服务端发来的（接收回调）；
> `Client*` 前缀 = 客户端发出的（**发送函数**）。
> 我按「前缀=方向=入站」理解，把发送函数当回调注册了。
>
> **扩展**：见到 `<Something>` 形式的函数指针字段，
> 先去 `VirtualChannelEntryEx` 的赋值处看它被指向什么，
> 再决定「该不该注册」「注册了会顶掉什么」。

**十轮返工的完整轨迹**：
1. `ClipboardFeatureMask` 默认 0
2. 上报时把文本取走了
3. 语义错：做成「按快捷键才同步」
4. 误报：判据本身就是正常态
5. 猜 `dataLen` 要手写 36 字节
6. CAPS 不回复 + 锁回调没注册
7. 双向没分离，误判「服务端不广播」
8. 反向漏了 `Format List Response`
9. 只做可观测化，没定位到根因
10. **覆盖了 FreeRDP 的发送函数**← 真根因

**共同点（写在最后给自己看）**：
> 十轮里有九轮在猜。唯一真正解决问题的一轮，是
> **去 FreeRDP 源码里确认「这个字段本来指向谁」**。
> `cliprdr_main.c` 一直在 `vendor/freerdp/` 里躺着，
> 它的 `VirtualChannelEntryEx` 赋值列表就是答案清单。

**验证判据**：
- 本地→远端：`CB_LOCK_CLIPDATA` → `ClientFormatDataResponse` → `ClientUnlockClipboardData`
- 远端→本地：`ServerFormatList` → `ClientFormatDataRequest` → `ServerFormatDataResponse` → `✅ 收到远端剪贴板文本`
- **两个方向必须分开验证**，它们失败时外观一模一样

> 🔴 **第七轮的结论「服务端不广播」是错的。** 用户日志里明明有两条
> `远端广播了剪贴板变化，请求数据`——服务端一直在广播。

**根因：漏了 `Format List Response` 这一步。** MS-RDPECLIP 的 Copy Sequence
（服务端 → 客户端方向）：

```
服务端 ──Format List────────────► 客户端   「我剪贴板里有这些格式」
客户端 ──Format List Response───► 服务端   ← 我们漏了这一步
服务端 ──Lock Clipboard Data───► 客户端
客户端 ──Format Data Request───► 服务端
服务端 ──Format Data Response──► 客户端
```

服务端是**看到确认之后才肯发数据**的。我们跳过响应直接索要，
它收到的是一条「没确认过」的请求，直接忽略——于是永远收不到数据，
**且没有任何错误**。现改为先 `respond_format_list(OK)` 再 `request_format_data`。

**顺带区分锁的两种语义**：`CB_LOCK_CLIPDATA` 靠 `msgFlags` 分方向——
带 `CB_LOCK_CLIPDATA_SUCCEEDED` 是「服务端要发数据给我们」，
裸锁是「服务端要从我们这里取」。之前一律当后者处理，反向就回错内容。

**验证判据**：
- 服务端广播：`ServerFormatList`
- **必须看到 `ClientFormatListResponse`（我们回的那条）**
- 之后才有 `ServerFormatDataResponse` —— 这是内容真正到达的信号

**探针新增 `watch` 动作**：只连接观察、不注入按键，用于排除按键干扰，
区分「服务端没广播」与「广播了但我们没取到」。

**教训（比技术修复更重要）**：
> **用户的日志 > 我的探针。** 上一轮探针里没看到 `ServerFormatList`
> 就判定「服务端不广播」，却没注意到用户日志里明明有两条广播记录。
> 探针是我构造的受控环境，它失败时**先怀疑探针**
> （组合键、焦点、时序都可能不对），而不是先否定用户的实测数据。

**八轮返工的完整轨迹**（值得留着当反面教材）：
1. `ClipboardFeatureMask` 默认 0 → 显式写 0x11
2. 上报时把文本取走，而远端是另发一条请求来要 → 拆两级
3. 语义错：做成「按快捷键才同步」而非自动双向同步
4. 误报：判「服务端禁用」而判据本身就是正常态 → 删整条链路
5. 猜 `dataLen` 要手写 36 字节 → FreeRDP 自己构包，撤销
6. **CAPS 从不回复** + **锁回调没注册** → 数据第一次真正过去
7. 双向未分离，把两件事当成一件 → 误判「服务端不广播」
8. **反向漏了 Format List Response** → 服务端不发数据

共同点：**每一轮都在猜，而不是先把参考实现的流程读完。**
`cliprdr_main.c` 的流程图（文件头部注释里就有 ASCII 时序图）应该在
第一次实现前就读完。

> ✅ **本地 → 远端：已验证走通。**
> ❌ **远端 → 本地：不通，判定为 Windows 侧该方向未开放。**

**这轮的关键不是猜，是把两个方向拆开。** 它们失败的表现完全一样
（「没反应」），混在一起永远定位不了。写了 `clipboard_probe`
（`crates/daisy-rdp/examples/`）走与 Cmd+V **完全相同**的代码路径，
拆成 `push` / `copy` 两个动作分别验证。

**本地 → 远端通了**（上一轮补的 CAPS 应答 + 锁回调确实生效）：
```
CB_LOCK_CLIPDATA          ← 服务端主动来取
ClientFormatDataResponse  ← 内容送出
ClientUnlockClipboardData ← 解锁
```

**远端 → 本地不通**：探针在远端模拟 Ctrl+A → Ctrl+C，截图确认
状态栏 `length: 80, lines: 3`（文本选中、复制执行了），
但服务端**一条 `CB_FORMAT_LIST` 都没广播**。
这个方向完全由服务端主导（客户端连远端有哪些格式都不知道，
没法主动拉），客户端侧该做的都做了，只能判定为 Windows 侧未开放。

**因此加了提示**：`ClipboardState::server_broadcast` 记录服务端
是否广播过，界面在**用户真的按过 Cmd+C 之后**且该标志仍为 false 时提示。
**必须等用户操作过才提示** —— 服务端在远端没动剪贴板时本来就不广播，
无条件提示就是第 5 轮那种必然误报的坑。

**剪贴板日志从 debug 提到 info** —— 之前用户日志级别是 info，
所以日志里**一条剪贴板记录都没有**，等于零可观测性。
关键节点现在全部 info：收到远端内容 / 推送本地内容 / CAPS 应答 /
MonitorReady / 服务端来取数据 / 确认格式列表。

**探针自己踩的两个坑**（写下来免得再犯）：
1. 组合键写成 `for key in [Ctrl, A, C] {按下; 松开}` →
   Ctrl 每个键之后都松开了，实际发出三个孤立按键。
   正确写法是**Ctrl 按住到底**。
2. `frame.pixels` 字段不存在，实际叫 `data`。

**验证判据（沿用并强化第六轮）**：
- 本地 → 远端：`CB_LOCK_CLIPDATA` → `ClientFormatDataResponse` → `ClientUnlockClipboardData`
- 远端 → 本地：远端复制后有没有 `ServerFormatList`
- 两个方向**必须分开验证**，它们失败时外观一模一样

**给用户的下一步**：Windows 上确认「允许剪贴板重定向」是否**两个方向都开**
（`fDisableClip=0` 只管本地方向，服务端→客户端另受组策略约束）。
也可换一台 Windows 机器试——若反向能用，即确认是这台机器的策略问题。

**「映射剪贴板」勾选项**（对应 mstsc）：`Host.clipboard` + 迁移 `002_clipboard.sql`。

**egui 吞按键**：`egui-winit` 处理 Cmd/Ctrl+V 时直接 return，只产出
`Event::Paste` 而不再产出 `Event::Key`（`egui-winit-0.36.2/src/lib.rs:1025`）。

**只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
`FileContentsRequest/Response` 分块传输，未实现。

> 🔴 **前五轮全在错误的假设上打转。** 试过 `dataLen`、试过
> `RedirectClipboard`、试过「服务端禁用剪贴板」、加过误报提示 —— 全是错的。
> 根因是两个**根本没写**的协议环节。

**根因一：`CB_CLIP_CAPS` 回调只记账，从不回复客户端 CAPS。**
FreeRDP 的 `cliprdr_client_capabilities`（`cliprdr_main.c:561`）末尾除了协商
功能位，还会 **`initialFormatListSent = FALSE`** —— 重置「首条格式列表」的闸门。
不回复 ⇒ 服务端那边协商停在中途，不知道我们宣告了什么格式 ⇒ 永不来索要数据；
且后续所有上报都被 `:693` 的 `if (filterList.numFormats == 0 && initialFormatListSent) return` 静默丢弃。

**根因二：服务端取数走「锁 → 数据 → 解锁」，我们一个回调都没注册。**
```
服务端 → CB_LOCK_CLIPDATA (clipDataId)
客户端 → CB_FORMAT_DATA_RESPONSE (数据)
客户端 → CB_UNLOCK_CLIPDATA          ← 缺这一步服务端一直等
```
`ServerLockClipboardData` 不在注册的 6 个回调里，`ClientUnlockClipboardData`
从来没被用过。服务端发完 Lock 就停住了。

**修复后真机日志首次完整跑通**：
```
CB_CLIP_CAPS → ClientCapabilities
CB_MONITOR_READY
ClientFormatList: [CF_UNICODETEXT|CF_UNICODETEXT]
CB_LOCK_CLIPDATA          ← 服务端来取了
ClientFormatDataResponse (40 bytes)
ClientUnlockClipboardData ← 解锁
```

**顺带修**：`formatName` 原来传 NULL，FreeRDP 走 `Stream_Zero` 把32字节格式名区
全填零（日志 `[CF_UNICODETEXT|(null)]`）。改成给 `"CF_UNICODETEXT"`。
**不是本次根因**，但空格式名确实不规范。

**另一个错误结论的纠正**：第4 轮我说 `RedirectClipboard`「不参与通道门控」——
那次搜索只扫了 `libfreerdp/`，**漏了 `client/`**。实际
`client/common/cmdline.c:6244` 把它映射成通道名。但我们手动装通道绕过了
这条路径，所以设不设都不影响本次修复。

**教训（这轮最值钱的一条）**：
> **"协议跑通"不等于"流程走完"。** 我盯了五轮「格式列表有没有发出去、
> 服务端有没有回 OK」，那些**全都是正常态**。真正的判据是
> **「服务端有没有来取数据」** —— 而这个信号我只看了截图上的文字变化，
> 一次都没去协议日志里找 `CB_LOCK_CLIPDATA`。
>
> 更根本的：前几轮我一直在**猜**（这个字段对不对、那个设置有没有用），
> 而**该做的是先读完协议实现**。`cliprdr_main.c` 一直在
> `vendor/freerdp/` 里躺着，把它的回调列表逐个对照一遍，
> 缺失的两项十分钟就能看见。

**验证判据（覆盖之前所有错误判据）**：
- ❌ 通道握手（`CB_CLIP_CAPS` / `CB_MONITOR_READY`）—— 只证明通道通了
- ❌ `CB_FORMAT_LIST_RESPONSE: CB_RESPONSE_OK` —— 只证明「报文收到了」
- ✅ **`CB_LOCK_CLIPDATA` 出现** —— 证明服务端真的来取数据了
- ✅ **`ClientFormatDataResponse` + `ClientUnlockClipboardData`** —— 证明内容真的过去了

**「映射剪贴板」勾选项**（对应 mstsc）：`Host.clipboard` + 迁移
`002_clipboard.sql`，放主机配置而非每次连接都问。关掉时连 `cliprdr` 通道都不装。

**egui 吞按键**：`egui-winit` 处理 Cmd/Ctrl+V 时直接 return，只产出
`Event::Paste` 而不再产出 `Event::Key`（`egui-winit-0.36.2/src/lib.rs:1025`）。
所以必须自己补发 Ctrl+V / Ctrl+C。

**只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
`FileContentsRequest/Response` 分块传输，未实现。
故 `FEATURE_MASK_TEXT` 刻意不开文件位（0x02 / 0x20）。

> ⚠️ **前一轮的"服务端禁用剪贴板"结论是错的**。两条证据都站不住：
> ① 任务栏"剪贴板图标带红叉"——放大后看清红叉在**喇叭**上（静音图标），
> 剪贴板图标没有红叉。**误读了截图**。
> ② "服务端零条 CB_FORMAT_LIST" —— 那次远端在 Notepad++ 里，
> 复制的可能是选区而非输入焦点，行为不确定，不能作为证据。
>
> **误报提示已删**：上一轮加的 `server_no_ask`（2 秒内没来索要就报
> "服务端未开放"）与我自己写的"远端按 RDP 规范本来只在用户粘贴时才索要"
> **自相矛盾**，必然误报——本地剪贴板每 500ms 自动推、远端没有粘贴动作，
> 自然不来索要。而且那条日志用 `warn`，把运行日志刷满了。已整条链路删除，
> 重发日志降为 `debug`。
>
> **真正的 bug：内容与按键没保序**。`Event::Paste` 原先是
> `send_clipboard`（内容等下一次 pump 才发）→ 补发 Ctrl+V（命令通道立即发），
> 而**命令队列在 pump 之前消费**——Ctrl+V 抢先到，粘出来是空白。
> 截图佐证：Notepad++ 状态栏 `length: 0`（粘贴动作执行了但没东西）。
> 修法：合并成 `Command::Paste`，会话线程内严格按序
> `send_clipboard` → `flush_clipboard_now` → 注入 Ctrl+V。
>
> **egui 吞按键**（关键）：`egui-winit` 处理 Cmd/Ctrl+V 时**直接 return**，
> 只产出 `Event::Paste` 而**不再产出 `Event::Key`**
> （egui-winit-0.36.2/src/lib.rs:1025）。所以「V」按键到不了远端，
> 必须自己补发 Ctrl+V / Ctrl+C。Cmd+C 同理。
>
> **「映射剪贴板」勾选项**（对应 mstsc 连接前那个）：`Host.clipboard` +
> 迁移 `002_clipboard.sql`。放主机配置而非每次连接都问。
> 关掉时连 `cliprdr` 通道都不装。
>
> **验证判据**：握手日志（`CB_CLIP_CAPS`/`CB_MONITOR_READY`）证明不了可用。
> 要看 `ClientFormatList` → `CB_FORMAT_LIST_RESPONSE`（远端真收到了），
> 以及粘贴时有没有 `ClientFormatDataRequest`（远端真来要数据了）。
>
> **只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
> `FileContentsRequest/Response` 分块传输，未实现。故 `FEATURE_MASK_TEXT`
> 刻意不开文件位（0x02 / 0x20）。

> 🔴 **当前结论：两个独立问题**。① Windows Server 侧禁用了剪贴板重定向
> （需在系统里开）；② **egui 会吞掉 Cmd+V 的按键**——这是代码 bug，已修。
>
> **踩坑（关键）**：`egui-winit` 处理 Cmd/Ctrl+V 时**直接 return**，只产出
> `Event::Paste` 而**不再产出 `Event::Key`**（egui-winit-0.36.2/src/lib.rs:1025）。
> 所以「V」按键到不了远端——远端只收到「剪贴板有新内容」，没人告诉它「现在粘贴」。
> 修法与 mstsc 一致：`Event::Paste` 先同步内容、**再补发 Ctrl+V**（顺序不能反）；
> `Event::Copy`/`Cut` 补发 Ctrl+C/Ctrl+X 让远端去复制。
>
> **「映射剪贴板」勾选项**（对应 mstsc 连接前那个）：`Host.clipboard` + 迁移
> `002_clipboard.sql`。放主机配置而非每次连接都问——问一次就得记住，记住就得落库。
> 关掉时连 `cliprdr` 通道都不装。
> 用户实测两个方向都不通，排查证据（三条独立）：
> ① 探针在远端 Notepad++ 注入 Ctrl+A→Ctrl+C，截图状态栏显示 `Sel: 15 | 1`
> （复制确实执行了）；② 服务端**一条 `CB_FORMAT_LIST` 都没发**；
> ③ 任务栏剪贴板图标**带红叉**——Windows 明确标示该功能被禁用。
>
> 本地→远端方向：格式列表发得出去、服务端还回 `CB_RESPONSE_OK`，
> 但**永远不来索要数据**。协议日志看着一切正常，内容就是送不过去。
>
> ⚠️ **解锁条件**：Windows「系统属性 → 远程 → 远程桌面 → 剪贴板」勾选允许
> （对应注册表 `HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp\fDisableClip = 0`）。
>
> 已为此加了可操作提示：上报后超时仍不索要数据就置 `server_no_ask`，
> 界面 toast 告诉用户去开那个选项——否则用户只会反复重试、以为 Daisy 坏了。
>
> **返工记录（四轮）**：
> - 轮1：`ClipboardFeatureMask` 默认 0，FreeRDP 在 cliprdr 的 8 处直接丢弃 → 显式写 0x11
> - 轮2：上报格式时把文本 `take()` 走了，而远端是**另发一条
>   `CB_FORMAT_DATA_REQUEST` 来要** → 拆 `pending_out` / `sending` 两级
> - 轮3：语义错——做成了「按 Cmd+V 才发、按 Cmd+C 才拉」，而真实远程桌面
>   是**自动双向同步**（一端复制另一端立刻能用，不按快捷键）→ 改为自动同步 + `last_synced` 防乒乓
> - 轮4：查出来是服务端配置问题，非代码 bug
>
> **踩过的坑**：`FreeRDP_RedirectClipboard` 在 FreeRDP 3 里只被 settings
> 存取、**不参与通道门控**（`libfreerdp` 全仓仅 4 处引用），设了也没用——
> 差点误判成根因。另曾以为 `CB_FORMAT_LIST` 的 `dataLen` 要手写
> `numFormats × 36`，读了 `cliprdr_packet_format_list_new` 才发现
> FreeRDP **自己构包并重算**，该改动已撤销。
>
> **验证判据**：通道握手日志（`CB_CLIP_CAPS`/`CB_MONITOR_READY`）
> **证明不了功能可用**。要看 `FORMAT_LIST_RESPONSE` 有没有回来，
> 以及远端复制时有没有 `ServerFormatList` 发过来。
>
> **只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
> `FileContentsRequest/Response` 分块传输，未实现。故 `FEATURE_MASK_TEXT`
> 刻意不开文件位（0x02 / 0x20）。

> ⚠️ **返工三次才做对。** 前两次都是我把"能走通"当成"能用"，用户两次实测失败。
>
> **坑一**：`FreeRDP_ClipboardFeatureMask` **默认为 0**，FreeRDP 在 cliprdr 的
> 8 处读它决定放不放行——为 0 就直接 return，**连回调都不调**。症状是
> 「通道握手正常、消息也收到，但收发毫无动静」。现显式写 `FEATURE_MASK_TEXT = 0x11`。
>
> **坑二**：上报格式列表时不能把文本取走——远端收到格式后是**另发一条
> `CB_FORMAT_DATA_REQUEST` 来要数据**的。拆成 `pending_out`（等上报）
> → `sending`（等被索要）两级。
>
> **坑三（语义错了，两次都没发现）**：前两版实现的是「按 Cmd+V 才发、
> 按 Cmd+C 才拉」，但**真实远程桌面是自动双向同步**——一端复制，另一端
> 立刻能用，不需要按任何快捷键。用户全程不碰 Daisy 的操作当然不触发。
> 现改为：远端内容一到就写进本地剪贴板 + 每 500ms 轮询本地推给远端，
> 用 `last_synced` 防两边乒乓。
>
> **顺带**：远端若一次不索要数据，`sending` 会一直非空导致**之后所有同步全废**
> （看起来像"用着用着剪贴板突然坏了"）。已加 2 秒超时重发。
>
> **验证判据（重要）**：通道握手日志（`CB_CLIP_CAPS` / `CB_MONITOR_READY`）
> **证明不了功能可用**。要看 `ClientFormatList` 发出去之后有没有
> `CB_FORMAT_LIST_RESPONSE`，那才是"远端真收到了"。
>
> **只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
> `FileContentsRequest/Response` 分块传输，未实现。故 `FEATURE_MASK_TEXT`
> 刻意不开文件位（0x02 / 0x20）。

> **首版返工两次**：第一次"验证通过"是我的误判（见下），返工后修掉两个根因。
>
> **踩坑一（首版就错）**：`FreeRDP_ClipboardFeatureMask` **默认为 0**，而 FreeRDP
> 在 cliprdr 的 8 处都要读它决定放不放行——为 0 就直接 return，**连回调都不调**。
> 表现是「通道握手正常、`CB_CLIP_CAPS`/`CB_MONITOR_READY` 都收到，但收发毫无动静」。
> 现在显式写 `FEATURE_MASK_TEXT = 0x11`。真机读回确认 0 → 0x11。
>
> **踩坑二**：上报格式列表时不能把文本取走——远端收到格式后是**另发一条
> `CB_FORMAT_DATA_REQUEST` 来要数据**的。拆成 `pending_out`（等上报）
> → `sending`（等被索要）两级。
>
> ⚠️ **协议跑通 ≠ 功能可用**。首版我拿 `CB_CLIP_CAPS`/`CB_MONITOR_READY`
> 两条日志当"验证通过"的证据，恰恰是它们**不能**证明数据能收发——
> 用户实测收发全无。判断剪贴板是否可用要看**内容有没有真的过去**。
>
> **只做文本**（`CF_UNICODETEXT`）：文件剪贴板要走 `CF_HDROP`(15) +
> `FileContentsRequest/Response` 分块传输，未实现。故 `FEATURE_MASK_TEXT`
> 刻意不开文件位（0x02 / 0x20），开了只会让远端以为我们支持文件然后卡住。
>
> 其余机制（`LoadChannels` 钩子、延迟 `try_bind`、自己装回调、`Mutex` 槽
> 走状态不走流）见下方"63 剪贴板"条目与提交 `ea8d8cb` / `3936bca`。

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 58 | 绑定整理 + RAII 封装层（上下文生命周期、回调 trampoline） | `daisy-rdp/src/freerdp.rs` | 单测：创建/销毁无泄漏 |
| 59 | 连接参数注入（host / port / user / password / domain / 分辨率 / 色深）。**地址走 `RdpTarget`，三种写法都要支持** | `daisy-rdp/src/settings.rs` | 参数落到 settings 生效；`RdpTarget` 的 `hostname()` 不含方括号、端口独立传 |
| 60 | 连接线程 + 帧回调 → `RgbaBuffer` 双缓冲 | `daisy-rdp/src/session.rs` | 拿到首帧 |
| 61 | 帧 → egui `TextureHandle` 显示 —— **完成**：帧序号、XRGB32→RGBA 转换、RDP 会话线程（`rdp_session.rs`）、画面视图（`views/rdp_view.rs`）、标签页集成 | `daisy-rdp/src/render.rs` + `daisy-app/rdp_session.rs` + `views/rdp_view.rs` | ✅ 真实 Windows Server：**画面显示在 Daisy 窗口内**，颜色正确、等比缩放居中 |
| 62 | 键鼠输入注入（修饰键、滚轮、右键、特殊键位）—— **完成**：扫描码表（宏生成，与枚举不可能走散）、扩展位、指针 / 滚轮标志、`RdpClient::send_input`、会话输入通道、视图事件捕获与**鼠标坐标反变换** | `daisy-rdp/src/input.rs` + `daisy-app/views/rdp_view.rs` | ✅ 真实 Windows：`Win+R` 弹出「运行」对话框（扩展键 + 字母）；点击命中「取消」按钮正中；**应用窗口内**注入同样生效。**2026-11-11 复验**：整句文本注入（`type:shutdown /l` → 远端真的注销）、左键点击命中开始按钮与任务栏图标、滚轮 8 格使记事本可见行从 16–40 变成 1–25 |
| 63 | 剪贴板 `cliprdr` 文本双向 | `daisy-rdp/src/clipboard.rs` | ✅ 双向通过。**根因是回声能力集**（服务端因此改用「锁」索要数据、正规取数请求永不到来）；Cmd+V 与 Ctrl+V 两条路径均真机验证，见 [docs/ACCEPTANCE-S8.md](docs/ACCEPTANCE-S8.md) |
| 64 | 分辨率调整：预设（720p / 1080p / 2K / 4K 等）+ 自定义宽高 + 跟随窗口，经 `disp` 通道 `SendMonitorLayout` 动态生效；带 200–300 ms 防抖；服务端不支持时降级为「需重连」并明确提示 | `daisy-rdp/src/display.rs` + `views/rdp_view.rs` | ✅ 真机 192.168.10.20：1024×768 → 1600×900 远端桌面真的重排（截图核对）。防抖实测 318ms；工具栏在校准后显示远端**真实**尺寸 |
| 64b | 画面缩放：适应窗口 / 铺满 / 原始大小 / 自定义比例（25%–400%），含**鼠标坐标反变换**与 HiDPI 处理 —— **完成**（缩放是本地显示设置，几何算在视图层而非协议层） | `daisy-app/src/views/rdp_view.rs`（`scale_geometry` + 工具栏） | ✅ 四档逐一截图核对：铺满无黑边、原始大小按设备像素 1:1、自定义档出滚动条；换档后坐标反变换仍准（`desktop_pos` 按 `image_rect` 反算） | **Windows 光标自绘**（服务端独立下发位图，见验收文档）|
| 64c | **RDP 地址层（G1/G2/G3）——已完成** | `daisy-rdp/src/target.rs` | 9 个单测；`spike/rdp_addr_probe.sh` 5 项地址层全过；真实主机 IPv4 出图 |
| 64d | **RDP over IPv6 的协议层验证** —— **客户端侧完成**：删掉已弃用的 `prefer_ipv6`（`ForceIPvX` 才是现代做法，且 FreeRDP 本来就逐个地址重试）；`HostAddr` 支持链路本地地址的 `%区域`（`fe80::1%en0` 原样交给 `getaddrinfo`）；界面 `host:port` 统一走 `daisy_core::endpoint()`（IPv6 加方括号） | `daisy-core/src/addr.rs` + `daisy-rdp/src/target.rs` + `tests/ipv6_transport.rs` | ✅ `::1` 与 `fe80::1%lo0` 上跑通 `getaddrinfo → TCP → TPKT → X.224 协商 → MCS Connect Initial`（断言到 BER `7F 65`）；整个应用连 `[::1]:3389` 的桩服务端，日志见 `docs/ACCEPTANCE-S8.md`。❌ **画面与输入未在 IPv6 上验证**（无可用 IPv6 RDP 目标，PLAN R16 降级但未关闭） |
| 65 | 断线、认证失败、证书警告、分辨率变更失败的错误处理 —— **完成**：证书指纹走 `known_hosts` 那套（`VerifyCertificateEx` 回调 + `rdp_certs` 表，首连记录、变更拒绝；编辑主机页可查看指纹并「重新信任」）；认证失败按 12 个 `ERRCONNECT_*` 分类，每种一句可照做的文案；笼统码附「阶段 + 常见原因」（含 CredSSP 加密 oracle）；FreeRDP 日志默认 WARN 落盘 | `daisy-rdp/src/certificate.rs` + `daisy-store/src/rdp_cert.rs` + `views/rdp_view.rs` | ✅ 单测 107 条（含 trampoline 真实指针路径）＋工作区 601 全绿；**2026-11-11 真机三判定全过**——首连 `FirstSight`（指纹 `f0:a3:…:3b:5b`）→ 一致 `Match` → 假指纹被拒（文案给出「记录为 de:ad:…、本次为 f0:a3:…」），指纹已落 `rdp_certs` |
| 66 | **S8 验收** | — | 🟡 **2026-11-11 真机回归完成**（证书 / 画面 / 键鼠 / 剪贴板 / 分辨率 / 断开流程，见 [`docs/PENDING-TESTS.md`](docs/PENDING-TESTS.md) 与 [ACCEPTANCE-S8](docs/ACCEPTANCE-S8.md)）。剩余两项都不是代码问题：IPv6 目标（虚机未启用 IPv6）与必须人在远端看的按键（鼠标侧键、CapsLock / NumLock / PrintScreen） |

> **⚠️ S8 一开始就要做两件事**：
> ① 给 `daisy-rdp` 加 `build.rs` 接 FreeRDP 链接后，**必须把它从 `scripts/check.sh` 的
> `CROSS_CHECK_CRATES` 里移出去**（bindgen 需要目标平台系统头文件，会报
> `'stdlib.h' file not found`）。
> ② 链 FreeRDP 前先确认 `RdpTarget::hostname()` 的结果**不带方括号**直接写进
> `FreeRDP_ServerHostname`，端口写 `FreeRDP_ServerPort`——实测带方括号会被
> `getaddrinfo` 拒绝。

---

## S9 · 界面与会话管理

> **进度**：步骤 67–74 全部完成，SSH 闭环可用并在真机验证（含浅色主题、经代理连接）。
> 会话工具栏（分辨率/缩放）随 S8 RDP 收尾时补——那时才有被调整的对象。
> 步骤 68 的分组树、步骤 73 的标签页拖拽重排、步骤 74 的全局 toast 浮层均已补齐；
> 至此 S9 除「等 RDP 的会话工具栏」外全部闭合。

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 67 | 主窗口布局：侧边栏 + 标签页区 + 状态栏。**会话工具栏（分辨率下拉、缩放、画质）留到 S8 RDP 收尾** | `daisy-app/src/main.rs` | 真机截图验证：主机列表 + SSH 会话 + 本地终端三者在位 |
| 68 | 主机列表：搜索、选中、双击连接、新建/编辑/删除；**分组树（两层，可折叠）、组内按名称排序、右键菜单（新建子分组/重命名/删除/移动到）** | `views/host_list.rs` | 真机：灌主机 → 自动连接 → 远端 shell 出现在终端；分组树截图验证（空分组/嵌套/未分组/排序） |
| 69 | 新建/编辑主机表单：协议、地址（IPv4/域名/IPv6 校验）、端口、用户名、密码/公钥两种认证、私钥口令、**分组下拉**、**代理下拉、跳板机下拉（排除自身、禁多级）、连通性测试（tokio TCP 探测）** | `views/host_form.rs` | 真机：经 SOCKS5 代理连接成功；保存后密码入加密库，重连免再输入 |
| 70 | 代理管理页面：侧边栏「代理」页 + 新建/编辑/删除表单（密码加密入库，留空保持原值） | `views/proxy_list.rs` + `views/proxy_form.rs` | 真机：灌代理 → 主机关联 → 经代理连通 |
| 71 | 设置页：主题、界面缩放、终端字号、回滚行数、光标形状、日志级别。改动即时生效并存 TOML | `views/settings.rs` + `theme.rs` | 预写 config.toml（theme=light, font_size=15）启动即浅色——配置加载链路验证 |
| 72 | 主题系统：深浅两套 `Palette`（ANSI 16 色共用）+ `Visuals` + 像素密度倍率；新建标签页立即应用当前外观 | `daisy-term/palette.rs` + `daisy-app/theme.rs` | 深浅两主题真机截图；切换即时生效 |
| 73 | 多会话生命周期：开（本地/SSH/跳板机）、关（显式收链路）、选中切换、连接失败可读提示；**拖拽重排标签页（拖到左/右半边决定插前插后，选中索引跟随）** | `daisy-app/src/session_mgr.rs` | 双会话并存（本地 + SSH）无卡顿；`plan_move` 9 个单测覆盖索引运算 |
| 74 | 统一错误提示：**全局 toast 浮层（右下角，6 秒后淡出，错误红色描边）** + 主机/代理/分组删除确认对话框 | `views/toast.rs` + `main.rs` | 真机截图确认浮层渲染；`fade_alpha`/`is_expired` 6 个单测 |

### 连接路径接线（步骤 69/55/57 的 UI 侧）

`main.rs` 的 `build_connection_plan` 把三种到达方式接上：

- **直连**：`SshParams` 默认 `DirectDialer`
- **代理**：`hosts.proxy_id` → `ProxyEndpoint`（含用户名密码）→ `build_dialer` → `with_dialer`
- **跳板机**：`hosts.jump_host_id` → 跳板机自身参数（同样支持代理）→ `connect_via_jump`；
  **目标的主机密钥策略必须显式传入**——`connect_via_jump` 原先用 `SshParams::new` 的默认
  策略（`known: None`），等于跳板机路径的 known_hosts 指纹核对整体失效（Mismatch 永不
  触发），已作为缺陷修复（`daisy-ssh/src/jump.rs`）
- **多级跳板机明确拒绝**（跳板机自身不能再配跳板机），防成环

### 修复的两个真 bug（演示中抓到）

1. **`DAISY_DATA_DIR` 只覆盖了库、没覆盖配置**：早先只有 `Store::open()` 读环境变量，
   `DaisyApp` 的 `paths` 走 `discover()`——出现「库是临时的、配置是本机的」分裂
   （演示 2 的浅色主题不生效就是这么发现的）。现收敛为入口解析一次、库与配置共用。
2. **`config.log_level` 覆盖 `DAISY_LOG`**：bootstrap 里 `apply_config` 无条件
   `apply_log_level`，把启动时环境变量指定的调试级别冲掉。现为 env 优先。

另修一个时序问题：`apply_config` 原先在 `open_local` 之前跑，且 `TerminalView`
创建时硬编码深色 palette——启动后第一个标签页（及此后新建的）用旧配色。
现由 `SessionManager` 记住当前外观，新建标签页立即应用。

---

## S10 · 打磨与分发

> **进度**：75–79 全部完成。打包脚本支持 `DAISY_PACKAGE_PROFILE=debug` 用于在受限环境
> 验证打包流程；**release 构建需在本机终端执行**（vendored OpenSSL 的 `install_dev`
> 在沙箱内会被文件策略拦截）。

| # | 步骤 | 产出 | 验证 |
|---|---|---|---|
| 75 | 应用图标与品牌资源（代码绘制：`>_` 终端提示符；`.ico` 留到 S11） | `assets/icons/` + `scripts/make-icon.py` | 16px 下仍可辨识；主程序用 `include_bytes!` 嵌入原始 RGBA 作窗口图标 |
| 76 | 日志落盘 + 「打开日志目录」入口 | `daisy-core/src/logging.rs` | 按日滚动（`daisy.<日期>`）、保留 7 天、无 ANSI 转义；3 个单测 + 真机验证；设置页可打开目录 |
| 77 | macOS 打包 `.app` / `.dmg` | `scripts/build-macos.sh` | .app 启动正常、Info.plist 正确读取、ad-hoc 签名通过；**打包时校验无 Homebrew 依赖（R9）** |
| 78 | 首次启动初始化数据库与默认配置 | 启动流程 | 空目录启动自愈：建数据/日志目录 + 建库 + schema 迁移，无告警 |
| 79 | README（构建、运行、截图、已知问题） | `README.md` | 按文档可复现 |
| 79b | **二级界面的表单几何收口**（标签 / 控件两条竖线、统一行高行距、自绘标题栏让 × 贴右边缘） | `views/mod.rs`、`docs/UI-POLISH.md` | ✅ 2026-11-08：`every_form_row_shares_the_same_two_columns` 钉住两列竖线（去掉修复即转红）；四个对话框见 `docs/dialogs.png` |
| 79c | **状态记忆：窗口尺寸 + 每台主机的远端分辨率** | `daisy-core/src/config.rs`（`WindowConfig`）、`main.rs`、`views/rdp_view.rs`、`daisy-store`（`hosts.resolution`） | ✅ 2026-11-11 真机：改窗 1000×700 → 重启开在 1000×700（CGWindow 读回）；RDP 切 1600×900 → 落库 → 重连直接以 1600×900 建连。顺带修掉「跟随窗口」首请求早于 disp 就绪后**永不重试** |

---

## S11 · Windows 适配（**开发完成后的必经阶段**）

> 开发阶段全程在 macOS 上。本阶段不是「可选优化」，是交付条件之一。
> 若 PLAN.md 8.1 的跨平台开发纪律执行到位，本阶段是**适配**而不是**重写**。
>
> **2026-11-07 开工**。当时没有可用的 Windows 机器（`192.168.10.20` 不可达），
> 所以先做「不需要真机」的部分：交叉检查闸门、平台分支代码、构建脚本、
> 文档。凡是必须真机才能确认的一律标 🟡，不写成已完成。
> 状态与判定标准见 `docs/PLATFORM-WINDOWS.md`。

| # | 步骤 | 产出 | 验证 | 状态 |
| --- | --- | --- | --- | --- |
| 80 | Windows 构建环境：VS Build Tools + CMake + vcpkg + Strawberry Perl + NASM + LLVM | `docs/DEVENV-WINDOWS.md` | 能编译一个 C 程序 | 🟡 文档就绪，环境待装 |
| 81 | Windows 版 FreeRDP 静态库构建脚本（MSVC，静态 CRT，vcpkg 提供 OpenSSL / zlib） | `scripts/build-freerdp.ps1` + 静态库 | 链接无缺失符号 | 🟡 脚本就绪，未跑过 |
| 82 | `daisy-rdp/build.rs` 增加 Windows 分支（MSVC 库路径与系统库，移除 macOS 六个框架） | 跨平台链接配置 | 两平台各自编译通过 | 🟡 Windows 分支已写；macOS 侧 ✅；真链接待验 |
| 83 | SQLCipher 在 Windows 上构建（vendored OpenSSL 需 Perl + NASM） | 加密库可用 | 建库 / 读写 / 加密校验通过 | 🟡 交叉 check 已过，真构建待验 |
| 84 | `daisy-store` 路径层切 `%APPDATA%` 验证 | 路径解析 | 数据库落到正确位置 | 🟡 走 `directories`，无平台分支；落盘位置待验 |
| 85 | `daisy-term` PTY 层切 ConPTY 验证 | 交互正常 | PowerShell 中 TUI 程序正常 | 🟡 已给 PowerShell 加 `-NoLogo -NoExit` + UTF-8 初始化，`DAISY_SHELL` 可替换 |
| 86 | `KeyProvider` 的 Windows 实现（DPAPI） | 代码 + 单测 | 切到 DPAPI 后仍能解库 | 🟡 实现 + 5 条单测已写，待真机跑 |
| 87 | 字体与主题在 Windows 上的渲染校验 | 截图 | 无错位、无缺字 | 🟡 等宽族挂 NSimSun；截图待真机 |
| 88 | SSH 双认证在 Windows 上回归（密码 + RSA） | 测试记录 | 两种方式均连通 | ⬜ 待真机 |
| 89 | RDP 在 Windows 上功能回归（画面 / 输入 / 剪贴板 / 分辨率调整 / 画面缩放） | 测试记录 | 五项全通 | ⬜ 待真机 |
| 90 | 代理隧道在 Windows 上回归（SOCKS5 / HTTP CONNECT） | 测试记录 | 均连通 | ⬜ 待真机 |
| 91 | Windows CI（`windows-latest` 构建 + clippy） | `.github/workflows/ci.yml` | CI 全绿 | ⬜ 等 FreeRDP 能上 CI 再开（job 已留注释） |
| 92 | Windows 打包 `.msi` / `.exe`（WiX 或 NSIS） | 安装包 | 干净机器可安装 | 🟡 便携目录 + zip 已有（`build-windows.ps1`）；msi 未做 |
| 93 | 跨平台一致性总回归（macOS 重跑全量） | 测试记录 | 两端行为一致，无回归 | 🟡 macOS 侧本轮已全绿，等 Windows 侧可比 |

**本轮额外完成（不在原计划里）**

| 项 | 内容 |
| --- | --- |
| 交叉检查闸门 | `scripts/cc-stub.sh` + `scripts/check-windows.sh`：把「带 C 依赖的 crate 只能排除」这条推翻，现在**全工作区**（含测试与示例）在 Windows 目标下 check + clippy 双零 |
| GUI 子系统 | `windows_subsystem = "windows"`，双击不弹黑框 |
| exe 资源 | `daisy-icon.ico`（8 档尺寸）+ `daisy-app/build.rs`（`winresource`） |

---

## 阶段交付检查点

| 检查点 | 完成标志 | 对应阶段 |
|---|---|---|
| CP1 | FreeRDP 能否构建的结论明确 | S1 结束 |
| CP2 | macOS CI 全绿，空窗口可跑 | S2 结束 |
| CP3 | 加密库可用，密码字段已加密 | S4 结束 |
| CP4 | 本地终端字符渲染正确 | S5 结束 |
| CP5 | SSH 两种认证方式均连通真实主机 **✅ 2026-10-12 达成**（密码与 RSA 各 7/7，见 docs/ACCEPTANCE-S6.md） | S6 结束 |
| CP6 | RDP 画面 + 输入 + 剪贴板 + **分辨率调整与缩放**全通 | S8 结束 |
| CP7 | macOS 安装包产出，开发阶段收尾 | S10 结束 |
| CP8 | **Windows 适配完成，两端行为一致** | S11 结束 |

---

## 建议执行顺序（务实版）

macOS 开发阶段（S0–S10）：

1. **先做 S1**（预研），拿到 FreeRDP 结论，避免后面返工
2. **S2 + S3 + S4** 连做，地基一次成型
3. **S6 + S5** 并行推进，先把 SSH 终端跑通——这是使用频率最高的功能
4. **S9 的最小版本**（主机列表 + 表单 + 标签页）插在这里，让 SSH 可用闭环
5. **S7 代理**补齐
6. **S8 RDP** 单独一个冲刺
7. **S10 打包**，macOS 侧可用闭环

Windows 适配阶段（S11）：

8. 环境搭建 → FreeRDP / SQLCipher 编译打通 → 逐模块回归 → CI → 打包

> **贯穿全程**：执行 PLAN.md 8.1 的 D1，每阶段结束跑一次 `cargo check --target x86_64-pc-windows-msvc`。这一步几乎零成本，能避免 S11 变成灾难。
