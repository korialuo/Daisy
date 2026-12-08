# Windows 侧：现状、已做、未验证

> 记录时间：2026-11-07；**2026-12-07 复核更新**（Windows 真机已跑通 0.3.17）。
> 目标：**最低支持 Windows 10**（x64）。
>
> 本文最初写于「没有可用 Windows 机器」的阶段，通篇标 `未验证`。后来在
> `win-dev`（Win10 IoT LTSC，经 RDP 操作）上完成了构建与运行验收，
> 状态矩阵已按实测结果改写；**仍未验证的项目保留原标记**，没有真机证据的一律不打勾。

---

## 1. 一句话结论

**Windows 侧已经能构建、能运行，RDP 主要能力在真机上验过。**
剩余缺口集中在「Windows 作为客户端去连别人」（SSH / 代理 / RDP 分辨率与缩放）
和打包形态（msi、CI job），不是编译或启动问题。

补充一条踩过的坑：**构建要用 cmd，不要用 PowerShell**——PS 5.1 的
`$ErrorActionPreference` 会把 cargo 写到 stderr 的正常进度当成错误并中止；
另外 `LIBCLANG_PATH` 要指向 `C:\LLVM\bin`（bindgen 需要 libclang）。

---

## 2. 状态矩阵

图例：✅ 已验证 ｜ 🟡 代码就绪、未验证 ｜ ⬜ 未开始 ｜ ❌ 有已知缺口

| # | 项目 | 状态 | 说明 |
| --- | --- | --- | --- |
| 1 | 全工作区 Windows 目标编译 | ✅ | `scripts/check-windows.sh`：check + clippy 全绿（含 `--all-targets`） |
| 2 | 路径层（`%APPDATA%\Daisy\data`） | ✅ | 走 `directories` 的 `data_dir()`，**比 macOS 多一层 `data`**；`daisy.db` / `key.bin` / `config.toml` / `logs` 都在里面 |
| 3 | GUI 子系统（不弹控制台） | ✅ | 真机启动只见窗口，无黑框控制台 |
| 4 | exe 图标 + 版本信息 | 🟡 | `.ico` 与 `winresource` 已编进 exe；资源管理器里的图标显示未逐一眼检 |
| 5 | 主密钥保护（DPAPI） | ✅ | 真机上生成了 `key.bin` 并能正常开库，说明 `CryptProtectData` / 解密链路通 |
| 6 | 本地 shell（PowerShell + UTF-8） | ✅ | 真机出提示符、中文正常；`DAISY_SHELL` 可整体替换 |
| 7 | 终端等宽中文字体 | ✅ | 等宽族挂 `simsun.ttc` 第 1 个（NSimSun 新宋体），真机显示正常 |
| 8 | 打开日志目录 | ✅ | `explorer <dir>`（跨平台分支已在 `logging.rs` 收口） |
| 9 | `build.rs` 的 Windows 链接分支 | ✅ | 首次链接一次过，23 个系统库够用 |
| 10 | FreeRDP MSVC 静态库构建脚本 | ✅ | `scripts/build-freerdp.ps1` 真机跑通 |
| 11 | 打包脚本 | 🟡 | `scripts/build-windows.ps1` 与手工 `copy + Compress-Archive` 都出过 zip；脚本本身未逐行复核 |
| 12 | ConPTY 交互（PowerShell 里跑 TUI） | 🟡 | ConPTY 本身在跑（能出提示符）；`vim` / `wsl` 里的方向键与 Tab 未验 |
| 13 | SSH 双认证（密码 + RSA） | ⬜ | Windows 上还没连过 SSH 主机 |
| 14 | RDP 五项 | 🟡 | 画面 / 键鼠 / 剪贴板（文本 + 文件，双向，含 Windows 端延迟渲染）已验；分辨率动态调整与四档缩放未在 Windows 客户端上验 |
| 15 | 代理隧道（SOCKS5 / HTTP CONNECT） | ⬜ | 需真机回归 |
| 16 | Windows CI job | 🟡 | 没有独立的 Windows runner：CI 在 macOS Intel runner 上跑 `scripts/check-windows.sh --clippy`（全工作区交叉 check），真机链接与运行仍靠手工；`build-windows.ps1` 未进 CI |
| 17 | msi / NSIS 安装包 | ⬜ | 目前只有「解压即用」的 zip |

---

## 3. 交叉检查闸门：为什么以前做不了，现在怎么做

`PLAN.md` 8.1 的 D1 要求「每阶段跑一次 `cargo check --target
x86_64-pc-windows-msvc`」，但 D1b 记着当时的结论：**带原生 C 依赖的 crate
只能排除**。原因很具体——`cargo check` 照样会跑构建脚本，而：

| 依赖 | 失败点 | 以前 | 现在 |
| --- | --- | --- | --- |
| `ring`（russh） | 调 C 编译器编 `curve25519.c`，macOS 上没有 Windows SDK 的 `assert.h` | 只能排除 `daisy-ssh` | 桩编译器建空 `.o`/`.a` 即过（`cargo check` 不链接，产物没人读） |
| `openssl-sys`（SQLCipher） | `perl ./Configure VC-WIN64A` 在 macOS 上直接拒绝 | 只能排除 `daisy-store`、连带 `daisy-app` | 假 OpenSSL 安装目录（借宿主头文件 + 空 `.lib`）；版本探测的预处理动作转交宿主 clang |
| `daisy-rdp` 的 bindgen | 要按目标平台解析系统头 | 只能出占位文件，整个 crate 编不过 | 交叉时复用宿主上一次真实生成的绑定，仅做类型检查 |

于是 `daisy-app` 现在也能被检查——**这正是本轮修掉的东西能落地的原因**：
`windows_subsystem`、DPAPI、字体、build.rs 分支全部在闸门里过了编译。

诚实的边界（也写进了 `scripts/check-windows.sh` 的头注释）：

- 产物是空 `.a`，**链接不出二进制**，不能 `cargo run`；
- `daisy-rdp` 交叉时用的是 macOS 那份绑定，Windows 上 `WaitForMultipleObjects`
  之类的签名差异**以真机构建为准**；
- `openssl-sys` 交叉时按宿主 OpenSSL 3.6 的宏判定 cfg，真实 Windows 上可能判定成
 另一个小版本——只影响它内部 cfg 分支，不影响我们的代码。

---

## 4. 这一轮改了什么

### 4.1 应用层

| 文件 | 改动 |
| --- | --- |
| `crates/daisy-app/src/main.rs` | 加 `#![cfg_attr(windows, windows_subsystem = "windows")]` |
| `crates/daisy-app/build.rs`（新建） | 仅 Windows 宿主：`winresource` 编 `.ico` + 版本信息进 exe |
| `crates/daisy-app/Cargo.toml` | `[target.'cfg(windows)'.build-dependencies] winresource` |
| `crates/daisy-app/src/store.rs` | 密钥来源按平台选：Windows → `DpapiKey`，macOS → `EmbeddedKey` |
| `crates/daisy-app/src/fonts.rs` | 新增 `monospace_candidates()`，Windows 等宽族挂 NSimSun |
| `crates/daisy-app/src/terminal.rs` | 测试模块加 `cfg_attr(windows, allow(dead_code))` |

### 4.2 密钥：从「混淆」到「真加密」

Windows 上不再用内置密钥（那是混淆，`strings` 一下就没）：

1. 首次运行生成 32 字节随机密钥，用 `CryptProtectData`（当前用户范围）加密后
   写 `%APPDATA%\Daisy\data\key.bin`；
2. 之后每次启动解密读回，SQLCipher 的库密钥与字段密钥都由它经 HKDF 派生；
3. 三条退路按优先级排好，避免把用户数据锁死：
   - `key.bin` 在 → 解密；**解不开就硬报错**（换个密钥只会得到更难查的错误）；
   - `key.bin` 不在、`daisy.db` 在 → 早期用内置密钥建的库，走 `EmbeddedKey`；
   - 两者都不在 → 全新安装，生成随机密钥；DPAPI 不可用时退回内置密钥且
     **不写 `key.bin`**，下次启动还能再试。

### 4.3 终端

- 默认 shell 是 `powershell.exe`（Win10 自带 5.1），三个参数各有原因：
  `-NoLogo` 去掉版权横幅；`-NoExit` 让初始化命令跑完留在交互模式
  （否则终端立刻「已结束」）；`[Console]::OutputEncoding=UTF8` 解决
  ConPTY 默认按控制台代码页（简中机器 936/GBK）转字节导致的中文乱码。
- `DAISY_SHELL=cmd.exe` 可整体替换，替换后不附加任何参数——
  真机上万一某版 PowerShell 不吃这套参数，用户不必等我们改代码。
- 等宽族挂 `simsun.ttc` 索引 1（NSimSun 新宋体）：`SimSun` 对拉丁是比例的，
  `NSimSun` 才等宽。macOS 没有对应候选，返回空表沿用原逻辑。

### 4.4 构建链

| 文件 | 作用 |
| --- | --- |
| `scripts/cc-stub.sh`（新建） | 桩编译器：建空产物；遇 `-E` 转交宿主 clang |
| `scripts/check-windows.sh`（新建） | 一条命令跑完全工作区 Windows 检查 |
| `scripts/check.sh` | 原「只查三个纯 Rust crate」换成调用上面的脚本 |
| `.github/workflows/ci.yml` | 同步 |
| `scripts/make-icon.py` | 增出 `daisy-icon.ico`（16/20/24/32/48/64/128/256） |
| `scripts/build-freerdp.ps1`（新建） | MSVC 静态库 + 静态 CRT；vcpkg 提供 OpenSSL/zlib |
| `scripts/build-windows.ps1`（新建） | 构建 + 整理 `dist\Daisy-windows-x64\` + zip |
| `crates/daisy-rdp/build.rs` | Windows 分支：库名、`VCPKG_ROOT`、23 个 Win32 系统库 |
| `Cargo.toml` | 新增 `windows-sys`（仅 `cfg(windows)` 引用） |

---

## 5. 真机验收：已完成与剩余

### 5.1 已跑通的流程（`win-dev`，Win10 IoT LTSC x64）

```powershell
# 0. 环境：VS Build Tools（含 MSVC + Windows SDK）+ Rust + CMake + Ninja + LLVM
winget install Microsoft.VisualStudio.2022.BuildTools
winget install Rustlang.Rustup
winget install Kitware.CMake Ninja-build.Ninja NASM.NASM StrawberryPerl.StrawberryPerl
winget install LLVM.LLVM          # bindgen 需要 libclang

# 1. vcpkg（OpenSSL / zlib 的静态版）
git clone https://github.com/microsoft/vcpkg "$env:USERPROFILE\vcpkg"
& "$env:USERPROFILE\vcpkg\bootstrap-vcpkg.bat"
[Environment]::SetEnvironmentVariable('VCPKG_ROOT', "$env:USERPROFILE\vcpkg", 'User')
# 重开终端

# 2. 构建 FreeRDP 静态库
pwsh -File scripts\build-freerdp.ps1 -Clean

# 3. 构建（**必须用 cmd**：PS 5.1 会把 cargo 的 stderr 当错误中止）
#    cmd 里先 set LIBCLANG_PATH=C:\LLVM\bin
cargo build -p daisy-app --release > C:\dev\build.log 2>&1

# 4. 整理产物
copy /Y target\release\daisy-app.exe dist\Daisy-windows-x64\daisy.exe
```

### 5.2 剩余项（按优先级）

| 检查 | 通过条件 | 失败先看 |
| --- | --- | --- |
| SSH（Windows 客户端） | 密码与 RSA 各连通一台真实主机 | 与 macOS 同一套代码，先看凭据解密 |
| 代理隧道 | SOCKS5 与 HTTP CONNECT 各通一次 | `daisy-net` 的 dialer |
| RDP 分辨率 / 缩放 | 拖窗口改分辨率；四档缩放切换 | `daisy-rdp/src/display.rs` |
| 终端 TUI | 在 `wsl` / `vim` 里方向键、Tab 不被界面截走 | `terminal.rs` 的 `EventFilter` |
| 双击 exe | 资源管理器显示雏菊图标（无黑框已确认） | `build.rs` 的 rc 编译告警 |
| 干净机器 | 没有 VC++ 运行库的机器上也能起（静态 CRT） | `build.rs` 的 `CMAKE_MSVC_RUNTIME_LIBRARY` |

已确认通过的：DPAPI 开库（`key.bin` 生成且能解）、本地 PowerShell 终端与中文显示、
双击启动无控制台、RDP 画面 / 键鼠 / 剪贴板（文本与文件双向、Windows 端延迟渲染）。

---

## 6. 已知风险（新增）

| # | 风险 | 等级 | 对策 |
| --- | --- | --- | --- |
| R19 | **FreeRDP 首次 MSVC 链接大概率缺库** | 低（已归档） | 实测首次链接一次通过；库清单仍在 `build.rs::configure_windows` 集中一处，将来缺库照旧按 `unresolved external` 逐个补 |
| R20 | **DPAPI 与登录方式耦合**：域账户、服务账户、漫游配置文件下行为可能不同 | 中 | 三条退路已排：解不开就硬报错并给出可执行的提示；DPAPI 不可用退回内置密钥且不写 `key.bin` |
| R21 | **ConPTY 的 UTF-8 假设未验证** | 中 | `DAISY_SHELL` 逃逸口；若 `[Console]::OutputEncoding` 在某版本上无效，改为启动脚本里 `chcp 65001` |
| R22 | 等宽中文的 NSimSun 在部分精简版 Windows 上缺失 | 低 | `monospace_candidates()` 返回空表时自动回落比例字体（只是对齐变差，不缺字） |
| R23 | `windows-sys` 只用于 DPAPI，版本固定在 0.59 | 低 | 与已存在的传递依赖同版本，不额外拉新树 |
