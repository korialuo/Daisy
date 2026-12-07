# Windows 侧：现状、已做、未验证

> 记录时间：2026-11-07
> 目标：**最低支持 Windows 10**（x64）。
> 当前没有可用的 Windows 机器（`192.0.2.20` 自 2026-11-07 起不可达，
> 见 `PENDING-TESTS.md`），所以这一轮做的是「代码与构建链」，
> **凡是需要真机才能确认的，本文一律标 `未验证`，不写成已完成。**

---

## 1. 一句话结论

**编译层面已经通了，运行时与构建链还差真机。**
全工作区（含测试与示例）在 `x86_64-pc-windows-msvc` 下 `cargo check` 与
`cargo clippy -D warnings` 双零，靠的是新建的 `scripts/check-windows.sh`
（做法见 §3）。真正挡路的只剩三件必须在 Windows 上做的事：
构建 FreeRDP 静态库、真实链接、运行验收。

---

## 2. 状态矩阵

图例：✅ 已验证 ｜ 🟡 代码就绪、未验证 ｜ ⬜ 未开始 ｜ ❌ 有已知缺口

| # | 项目 | 状态 | 说明 |
| --- | --- | --- | --- |
| 1 | 全工作区 Windows 目标编译 | ✅ | `scripts/check-windows.sh`：check + clippy 全绿（含 `--all-targets`） |
| 2 | 路径层（`%APPDATA%\Daisy`） | ✅ | 走 `directories`，无平台分支；`AppPaths` 单测覆盖 |
| 3 | GUI 子系统（不弹控制台） | 🟡 | `#![cfg_attr(windows, windows_subsystem = "windows")]`；需真机确认双击无黑框 |
| 4 | exe 图标 + 版本信息 | 🟡 | `assets/icons/daisy-icon.ico`（8 档尺寸）+ `crates/daisy-app/build.rs`（`winresource`） |
| 5 | 主密钥保护（DPAPI） | 🟡 | `daisy_core::key::DpapiKey`，5 条单测已写、**只能在 Windows 上跑** |
| 6 | 本地 shell（PowerShell + UTF-8） | 🟡 | `-NoLogo -NoExit -Command [Console]::OutputEncoding=UTF8`；`DAISY_SHELL` 可整体替换 |
| 7 | 终端等宽中文字体 | 🟡 | 等宽族挂 `simsun.ttc` 第 1 个（NSimSun 新宋体） |
| 8 | 打开日志目录 | ✅ | `explorer <dir>`（早就有，跨平台分支已在 `logging.rs` 收口） |
| 9 | `build.rs` 的 Windows 链接分支 | 🟡 | 库名、库目录、23 个 Win32 系统库已列出；**首次链接大概率要补库** |
| 10 | FreeRDP MSVC 静态库构建脚本 | 🟡 | `scripts/build-freerdp.ps1`，选项与 macOS 版逐条对应 |
| 11 | 打包脚本 | 🟡 | `scripts/build-windows.ps1`：目录 + zip；msi 安装包未做 |
| 12 | ConPTY 交互（PowerShell 里跑 TUI） | ⬜ | `portable-pty` 在 Windows 走 ConPTY，需真机验证 |
| 13 | SSH 双认证（密码 + RSA） | ⬜ | 代码与平台无关，需真机回归 |
| 14 | RDP 五项（画面/输入/剪贴板/分辨率/缩放） | ⬜ | 需真机回归 |
| 15 | 代理隧道（SOCKS5 / HTTP CONNECT） | ⬜ | 需真机回归 |
| 16 | Windows CI job | 🟡 | `ci.yml` 里的 `windows` job 仍是注释状态，等 FreeRDP 构建能上 CI 再开 |
| 17 | msi / NSIS 安装包 | ⬜ | S11 步骤 92 |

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
   写 `%APPDATA%\Daisy\key.bin`；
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

## 5. 真机到手后照着做（S11 剩余）

按顺序，前一步不通就不要往下走。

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

# 2. 两个 crates 先单独过一遍（不涉及 FreeRDP，失败点最少）
cargo test -p daisy-core          # DPAPI 那 5 条用例第一次真正跑起来
cargo test -p daisy-term

# 3. 构建 FreeRDP 静态库
pwsh -File scripts\build-freerdp.ps1 -Clean

# 4. 链接（第一次大概率报 unresolved external，把库名补进 build.rs 的数组）
cargo build -p daisy-app

# 5. 打包
pwsh -File scripts\build-windows.ps1
```

**判定标准**

| 检查 | 通过条件 | 失败先看 |
| --- | --- | --- |
| DPAPI 单测 | 5/5 通过；`key.bin` 里搜不到明文密钥 | `dpapi` 模块的 `protect` / `unprotect` |
| 双击 exe | 不弹黑框；资源管理器显示雏菊图标 | `main.rs` 的 `windows_subsystem`；`build.rs` 的 rc 编译告警 |
| 首次运行 | `%APPDATA%\Daisy` 下出现 `daisy.db` + `key.bin`，日志里「密钥来源：Windows DPAPI」 | `key_provider` 分支 |
| 本地终端 | PowerShell 起来即有提示符；`dir` 的中文文件名不乱码 | `DAISY_SHELL`；`[Console]::OutputEncoding` |
| 终端 TUI | 在 `wsl` / `vim` 里方向键、Tab 不被界面截走 | `terminal.rs` 的 `EventFilter` |
| SSH | 密码与 RSA 各连通一台真实主机 | 与 macOS 同一套代码，先看凭据解密 |
| RDP | 画面 / 键鼠 / 剪贴板 / 分辨率 / 缩放 五项 | `PENDING-TESTS.md` 的 P1（证书）与 P3 |
| 代理 | SOCKS5 与 HTTP CONNECT 各通一次 | `daisy-net` 的 dialer |
| 干净机器 | 没有 VC++ 运行库的机器上也能起（静态 CRT） | `build.rs` 的 `CMAKE_MSVC_RUNTIME_LIBRARY` |

---

## 6. 已知风险（新增）

| # | 风险 | 等级 | 对策 |
| --- | --- | --- | --- |
| R19 | **FreeRDP 首次 MSVC 链接大概率缺库** | 中 | 库清单在 `build.rs::configure_windows` 集中一处，按 `unresolved external` 逐个补；不改业务代码 |
| R20 | **DPAPI 与登录方式耦合**：域账户、服务账户、漫游配置文件下行为可能不同 | 中 | 三条退路已排：解不开就硬报错并给出可执行的提示；DPAPI 不可用退回内置密钥且不写 `key.bin` |
| R21 | **ConPTY 的 UTF-8 假设未验证** | 中 | `DAISY_SHELL` 逃逸口；若 `[Console]::OutputEncoding` 在某版本上无效，改为启动脚本里 `chcp 65001` |
| R22 | 等宽中文的 NSimSun 在部分精简版 Windows 上缺失 | 低 | `monospace_candidates()` 返回空表时自动回落比例字体（只是对齐变差，不缺字） |
| R23 | `windows-sys` 只用于 DPAPI，版本固定在 0.59 | 低 | 与已存在的传递依赖同版本，不额外拉新树 |
