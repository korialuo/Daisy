# Daisy

[![CI](https://github.com/korialuo/Daisy/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/korialuo/Daisy/actions/workflows/ci.yml) [![release](https://img.shields.io/github/v/release/korialuo/Daisy?label=release&color=blue)](https://github.com/korialuo/Daisy/releases)

跨平台的远程连接工具：SSH、RDP、SFTP，代理隧道与跳板机，单窗口多标签。

界面用 egui 绘制，终端渲染基于 `alacritty_terminal`，本地库用 SQLCipher 加密，
凭据字段再用 HKDF 派生密钥做一层 AES-256-GCM。

![主界面](assets/screenshots/main.png)

新建主机表单：

![新建主机](assets/screenshots/host-form.png)

## 功能现状

| 能力 | 状态 |
| --- | --- |
| 本地终端（PTY + VTE 渲染，`vim` 彩色正常） | ✅ |
| 终端文本选择与复制粘贴（拖选 / 双击选词 / 三击选行、右键菜单复制粘贴、`⌘C` `⌘V`） | ✅ |
| SSH：密码 / RSA 密钥双认证，IP / 域名 / IPv6 | ✅ 已在真实 Linux（CentOS Stream 9 / OpenSSH 9.9）验收 |
| SSH：ZMODEM 文件传输（兼容远端 `rz` / `sz`，保存框 / 发送框、进度浮层、Ctrl+C 取消） | ✅ 已在真实 Debian OpenSSH + lrzsz 验收 |
| SFTP 文件管理：浏览、上传、下载、删除、复制粘贴 | ✅ |
| 代理隧道：SOCKS5 / HTTP CONNECT / 跳板机（ProxyJump） | ✅ |
| 主机管理：分组树（两层）、搜索、右键菜单、拖拽排序、多标签重排 | ✅ |
| 主题（深色 / 浅色，浅色为 electerm GitHub 配色）、界面缩放、终端字号与配色 | ✅ |
| 全局提示浮层、状态栏、日志落盘 | ✅ |
| 会话页签：左侧连接状态圆点（连接中/绿、断开/红），`RDP` / `SSH` 徽标用协议色 | ✅ |
| 窗口：记住上次大小、位置与全屏状态；上次所在显示器不在线时自动回到当前主屏 | ✅ |
| SSH：底部状态栏远端资源监控（CPU / 内存 / 物理网卡吞吐，2 秒采样，悬停看逐网卡明细） | ✅ |
| RDP：连接、认证、画面显示（FreeRDP 3.x FFI + 专用会话线程） | ✅ 已在真实 Windows Server 上验证出图 |
| RDP：键鼠输入注入（键盘扫描码、鼠标按键、滚轮，含坐标反变换） | ✅ 真实 Windows 上验证操作生效 |
| RDP：画面缩放四档（适应窗口 / 铺满 / 原始大小 / 自定义 25%–400%，按主机记忆） | ✅ |
| RDP：Windows 光标（服务端下发位图 → 本地解码绘制，画出后隐藏本机光标） | ✅ |
| RDP：剪贴板（文本与文件，双向；文件走 MS-RDPECLIP 分片传输） | ✅ 已在真实 Windows 上双向验收 |
| RDP：剪贴板延迟渲染（Windows 端粘贴时才取字节，与 mstsc 一致） | ✅ |
| RDP：证书指纹（首连记录，变更时二次确认） | ✅ |
| RDP：分辨率动态调整（跟随窗口 / 固定档，按主机记忆） | ✅ |
| RDP：内容放大倍数（100%–500%，独立于分辨率，按主机记忆） | ✅ |
| RDP：状态栏链路读数（实测带宽 + 实际帧率；RTT 恒为 0，不显示） | ✅ |
| 自动更新：启动后后台检查 GitHub Release，按平台 + 架构挑资产，一键下载、校验 sha256、替换并重启 | ✅ |
| Windows 适配 | ✅ 真实 Windows 10 x64 上构建运行（静态链接 `+crt-static`）；Windows ARM64 支持（`-Arch arm64`） |

## 构建

前置：

- **Rust 1.99**：`rust-toolchain.toml` 已固定版本，进入目录时 rustup 会自动切换
- **FreeRDP 3.x 静态库**：首次构建前先拉源码、再编库（两个脚本，互不代劳）
- Xcode Command Line Tools（macOS 本地开发）

```bash
scripts/fetch-freerdp.sh    # 首次：拉 FreeRDP 3.32.1 源码到 vendor/freerdp（带 SHA256 校验）
scripts/build-freerdp.sh    # 首次：编静态库到 vendor/dist/freerdp-macos-<arch>，耗时较长
cargo build --release -p daisy-app
```

Windows（PowerShell 5.1 或 pwsh 均可）：

```powershell
scripts\fetch-freerdp.ps1            # 首次：拉 FreeRDP 3.32.1 源码到 vendor\freerdp（带 SHA256 校验）
scripts\build-freerdp.ps1            # 首次：编静态库到 vendor\dist\freerdp-windows-x64，耗时较长
cargo build --release -p daisy-app
```

工作区有多个 crate，`cargo build/run` 要带 `-p daisy-app`，否则 cargo 会报
「could not determine which binary to run」。

## 运行

```bash
cargo run --release -p daisy-app      # 或 ./target/release/daisy-app
```

打包成 macOS 应用：

```bash
scripts/build-macos.sh       # → dist/Daisy.app 与 dist/Daisy-<版本>-release.dmg
```

打包脚本会校验二进制没有指向 Homebrew / `/usr/local` 的动态库依赖——
本机装了 Homebrew 时，动态依赖会让程序在干净机器上直接起不来。

Windows 侧没有安装包：解压 `dist\Daisy-windows-<arch>\daisy.exe` 双击就能运行，
静态链接、不依赖 VC 运行时，拷到别的机器也一样。

### Windows（最低 Windows 10，支持 x64 与 ARM64）

前置比 macOS 多几样（MSVC + CMake + vcpkg + Perl + NASM + LLVM）。
可用 `scripts\install-deps-windows.ps1` 一键检查/补齐；ARM64 还需在 VS Installer
勾选「MSVC v143 ARM64 生成工具」，并使用 LLVM 自带的 `clang.exe`（`ring` 在
Windows ARM64 上强制要求）。

```powershell
# 首次：FreeRDP 静态库（vcpkg 提供 OpenSSL/zlib），ARM64 用 -Arch arm64
pwsh -File scripts\build-freerdp.ps1 -Clean -Arch x64
pwsh -File scripts\build-freerdp.ps1 -Clean -Arch arm64

# 打包 → dist\Daisy-windows-x64\{daisy.exe} + dist\Daisy-windows-x64.zip
pwsh -File scripts\build-windows.ps1 -Arch x64
# ARM64 → dist\Daisy-windows-arm64\{daisy.exe} + dist\Daisy-windows-arm64.zip
pwsh -File scripts\build-windows.ps1 -Arch arm64
```

已在 Windows 10 x64 与 Windows on ARM 真机上构建、运行并验收：RDP 画面、键鼠注入、
剪贴板（文本与文件、双向复制粘贴）都跑通过。产物是单个 `daisy.exe`（`+crt-static`
静态链接，不依赖 VC 运行时），双击即可运行。

GitHub Release 的资产名约定（在线更新会按平台 + 架构匹配）：
`Daisy-<版本>-release.dmg`、`Daisy-<版本>-windows-x64.zip`、
`Daisy-<版本>-windows-arm64.zip`。

构建时**用 cmd 而不是 PowerShell**：PS 5.1 会把 cargo 的 stderr 当 ErrorRecord 中止。

## 质量门禁

```bash
scripts/check.sh             # fmt 检查 + clippy 零警告 + 全量测试 + 交叉编译检查
scripts/check-windows.sh     # 只跑 Windows 目标交叉检查（全工作区，含 clippy 可选）
```

单个环节也可以单独跑：

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Windows 目标交叉检查不是简单的 `cargo check --target`——带原生 C 代码的依赖
（`ring` / `sqlcipher` / `openssl`）在 macOS 上会先把构建脚本跑挂，我们的代码
根本轮不到编译。`scripts/cc-stub.sh` 用桩编译器 + 假 OpenSSL 目录把这段绕过去：
把「编译第三方 C 依赖」换成「建空产物文件」，只在预处理（`-E`，openssl-sys 认版本要用）
时转交宿主 clang。所以**连 `daisy-app` 一起查**。

GitHub Actions（`.github/workflows/ci.yml`）跑的就是上面这套：

| job | 内容 |
|---|---|
| `格式检查` | Ubuntu + `cargo fmt --all -- --check`，秒级 |
| `macOS` | `macos-15-intel`：编译 FreeRDP 静态库（按脚本哈希缓存）→ clippy 零警告 → 全量测试 → Windows 交叉 check |

失败时会把完整日志推到 `ci-logs` 分支：公开仓库的 job 日志要授权才能下载，
这个分支任何人都能直接看。注意 CI 只验证「能编译、测试通过」，
**RDP / SSH 的真实链路仍需在真机上验**。

## 数据与日志

| 内容 | macOS | Windows |
| --- | --- | --- |
| 加密库 | `~/Library/Application Support/Daisy/daisy.db` | `%APPDATA%\Daisy\data\daisy.db` |
| 主密钥 | 无（内置密钥） | `%APPDATA%\Daisy\data\key.bin`（DPAPI 加密） |
| 配置 | `~/Library/Application Support/Daisy/config.toml` | `%APPDATA%\Daisy\data\config.toml` |
| 日志 | `~/Library/Application Support/Daisy/logs/daisy.<日期>` | `%APPDATA%\Daisy\data\logs\daisy.<日期>` |

Windows 上多出的 `data` 层来自 `directories` crate 的 `data_dir()`（`%APPDATA%\Daisy` 下
只有一个 `data` 目录，真正的文件都在里面）。

日志按日滚动、保留 7 天；界面「设置 → 日志 → 打开」可直接打开目录。
配置文件**只在改动过配置时才生成**——没改过就用内置默认值。

**两个平台的密钥强度不同**：macOS 用内置密钥（混淆，`strings` 一下就能还原），
Windows 用 DPAPI（真随机的密钥，绑定当前 Windows 用户）。这条差异是
`daisy-core/src/key.rs` 里两个 `KeyProvider` 实现，调用方不用管。

## 开发辅助

| 环境变量 | 用途 |
| --- | --- |
| `DAISY_DATA_DIR` | 覆盖数据目录（库、配置、日志一起走）。灌测试数据、隔离验证用 |
| `DAISY_LOG` | 日志级别，**优先于**配置里的 `log_level` |
| `DAISY_SMOKE_MS` | 指定毫秒后自动关窗；窗口固定到 (80,80)、尺寸 1200×800，便于自动化截图 |
| `DAISY_SMOKE_AUTOCONNECT` | 启动后自动连接指定名称的主机（走与双击完全相同的那条路径） |
| `DAISY_SMOKE_SELECT` | 启动后选中指定名称的主机（选中态的强调条、底部操作条用于截图核对） |
| `DAISY_SMOKE_TERM_INPUT` | 首帧后往本地终端输入一段文本（`\n` 表示回车），用于截取带输出的终端画面 |
| `DAISY_SMOKE_RDP_SCALE` | 强制 RDP 会话的初始缩放档（`fit`/`fill`/`actual`/`custom`），用于逐档截图核对 |
| `DAISY_SMOKE_RDP_DETACH` | 出图后自动把画面独立到单独窗口，用于核对弹窗与全屏 |
| `DAISY_SMOKE_RDP_KEY` | 会话出图后注入输入：`win+r` 发按键、`move:x,y` 把指针移到指定桌面坐标（用于验证光标位置） |
| `DAISY_SMOKE_OPEN` | 启动即打开某个窗口：`settings` / `new-host` / `new-proxy` / `edit-host:<名称>`。用于无人值守核对窗口布局 |
| `DAISY_SMOKE_UPDATE` | 启动即检查一次更新；取 `full` 时自动走完「发现 → 下载 → 替换 → 重启」 |
| `DAISY_UPDATE_API` | 覆盖更新检查地址（指向本地假 release 服务，端到端验证自动更新用） |
| `DAISY_SEED_PASSWORD` | `seed_host` 示例读口令用（口令不进命令行，避免被 `ps` 看到） |

还有一批只用于验收的钩子（RDP 分辨率 / DPI / 缩放 / 粘贴 / 确认，SFTP 自动下载，
字体切换、窗口缩放、剪贴板文件），完整清单与语义见 `crates/daisy-app/src/main.rs` 顶部注释。

演示数据与截图辅助：

```bash
DAISY_DATA_DIR=/tmp/daisy-demo cargo run -p daisy-app --example seed_group_demo
DAISY_DATA_DIR=/tmp/daisy-demo DAISY_SMOKE_MS=8000 cargo run -p daisy-app
```

图标资源由 `scripts/make-icon.py` 生成（需要 Pillow），产出
`assets/icons/` 下的 PNG / ICNS / 原始 RGBA（后者由主程序 `include_bytes!` 嵌入，
省掉一个 PNG 解码依赖）。

## 已知问题

- **RDP over IPv6 只验证到地址层**：地址解析与 TCP 建立已实测，协议层（握手/画面/输入）
  仍缺 IPv6 目标机，未做端到端验证。
- **macOS 上远端文件的粘贴方式受限**：Finder 的右键菜单里没有「粘贴项目」，只能 `⌘V`。
  原因是系统只接受磁盘上真实存在的 `file-url`（`NSFilePromiseProvider` 在 Finder 里读不到），
  所以远端文件会先落到 `~/Library/Caches/Daisy/clipboard/<时间戳>/` 再挂剪贴板；
  这批文件在下次复制或超过 24 小时后自动清理。超过 8 MB 时会先问是否接收——两级 RDP 链里
  外层的文件通常并不需要。
- **本地库密钥内置**：按设计取舍——密钥硬编码在二进制里，属于**混淆而非加密**，
  挡不住对本地文件有读取权限的攻击者（Windows 侧用 DPAPI，是真加密）。
- **日志级别跟随配置文件时**：改级别即时生效，但若启动时设了 `DAISY_LOG`，
  环境变量在整个进程生命周期内优先。
- **打包未做公证**：`scripts/build-macos.sh` 只做 ad-hoc 签名，本机与内部测试可用；
  对外分发需要 Developer ID 证书与公证流程。

## 许可证

MIT，见 [LICENSE](LICENSE)。

## 目录结构

```
crates/
  daisy-core/     领域模型、配置、地址解析、密钥、日志初始化（不依赖 GUI 与协议）
  daisy-store/    SQLCipher 加密库、schema 迁移、字段级加密
  daisy-net/      SOCKS5 / HTTP CONNECT 拨号器、隧道、端口转发
  daisy-ssh/      russh 会话、认证、跳板机、known_hosts
  daisy-rdp/      FreeRDP FFI 绑定、RAII 封装、剪贴板通道、目标地址解析
  daisy-term/     PTY、VTE 网格、渲染、配色
  daisy-app/      egui 界面、会话管理、视图（终端 / RDP / SFTP / 设置）
assets/icons/     应用图标（由 scripts/make-icon.py 生成）
scripts/          构建、打包、质量门禁、图标生成、dmg 布局
vendor/           FreeRDP 源码与静态库（由 scripts/fetch-freerdp.sh 拉取，不入库）
```
