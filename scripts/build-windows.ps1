<#
.SYNOPSIS
  在 Windows 上构建 Daisy 并打包成便携目录 + zip。

.DESCRIPTION
  前置条件（缺一不可）：
    1. Visual Studio Build Tools（MSVC 链接器 + rc.exe）
    2. Rust 工具链（rustup，msvc 目标）
    3. LLVM —— bindgen 需要 libclang 解析 FreeRDP 头文件
       winget install LLVM.LLVM
    4. FreeRDP 静态库 —— 先跑 scripts\build-freerdp.ps1
       （build.rs 会去 vendor\dist\freerdp-windows-* 找）

  产物：dist\Daisy-windows-x64\daisy.exe 以及同名 zip。

.PARAMETER DebugBuild
  构建 debug 版（默认 release）。

  名字不能叫 `Debug`：那是 PowerShell 的公共参数，`[CmdletBinding()]` 下
  重复声明会直接报「A parameter with the name 'Debug' was defined multiple times」。

.EXAMPLE
  pwsh -File scripts/build-windows.ps1                 # release
  pwsh -File scripts/build-windows.ps1 -DebugBuild     # debug
#>

[CmdletBinding()]
param(
    [switch]$DebugBuild,
    # 目标架构：x64（默认）或 arm64（Windows on ARM）
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64'
)

$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Profile = if ($DebugBuild) { 'debug' } else { 'release' }
$Triple = if ($Arch -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
$Stage = Join-Path $Root "dist\Daisy-windows-$Arch"
$Zip = Join-Path $Root "dist\Daisy-windows-$Arch.zip"

function Write-Step([string]$Message) {
    Write-Host ""
    Write-Host "[build-windows] $Message" -ForegroundColor Cyan
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Error "找不到 cargo。先装 rustup：https://rustup.rs"
}

$freerdp = Get-ChildItem (Join-Path $Root 'vendor\dist') -Directory -Filter "freerdp-windows-$Arch" -ErrorAction SilentlyContinue |
    Sort-Object Name | Select-Object -Last 1
if (-not $freerdp) {
    Write-Error "vendor\dist 下没有 freerdp-windows-$Arch 产物。先跑 scripts\build-freerdp.ps1 -Arch $Arch。"
}
Write-Step "FreeRDP：$($freerdp.FullName)"

# 头文件完整性：build.rs 只按目录名挑产物，目录在但 include 缺失（只拷了
# lib、或 build-freerdp.ps1 半路失败）时，会一直跑到 bindgen 才报出
# 「freerdp/freerdp.h file not found」，很难看出是产物不完整。在这里提前拦下。
$freerdpHeader = Join-Path $freerdp.FullName 'include\freerdp3\freerdp\freerdp.h'
$winprHeader = Join-Path $freerdp.FullName 'include\winpr3\winpr\winpr.h'
$missing = @($freerdpHeader, $winprHeader) | Where-Object { -not (Test-Path $_) }
if ($missing.Count -gt 0) {
    Write-Error @"
FreeRDP 产物目录不完整：$($freerdp.FullName)

缺少头文件（bindgen 解析头文件必需）：
  $($missing -join "`r`n  ")

修复二选一：
  a) 从有完整产物的机器拷贝整个 freerdp-windows-$Arch 目录（含 include 与 lib），
     放到本仓库 vendor\dist\ 下；
  b) 本机重新产出：
     pwsh -ExecutionPolicy Bypass -File scripts\build-freerdp.ps1 -Arch $Arch
"@
}

# libclang：bindgen 靠它解析头文件。没有就提前报，别等到链接阶段。
# LLVM 不一定装在 `C:\Program Files\LLVM`：也可能是 `C:\LLVM`（winget 自定义路径）、
# 或者只在 PATH 上。按 clang.exe 所在目录、常见目录依次找，别再写死一条路径。
if (-not $env:LIBCLANG_PATH) {
    $candidates = @()
    $clangCmd = Get-Command clang.exe -ErrorAction SilentlyContinue
    if ($clangCmd -and $clangCmd.Source) {
        $candidates += (Join-Path (Split-Path -Parent $clangCmd.Source) 'libclang.dll')
    }
    $candidates += @(
        'C:\Program Files\LLVM\bin\libclang.dll',
        'C:\LLVM\bin\libclang.dll',
        (Join-Path $env:ProgramFiles 'LLVM\bin\libclang.dll')
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path $candidate)) {
            $env:LIBCLANG_PATH = Split-Path -Parent $candidate
            Write-Step "自动设置 LIBCLANG_PATH=$env:LIBCLANG_PATH"
            break
        }
    }
    if (-not $env:LIBCLANG_PATH) {
        $where = (& cmd /c 'where libclang.dll 2>nul' | Select-Object -First 1)
        if ($where -and (Test-Path $where)) {
            $env:LIBCLANG_PATH = Split-Path -Parent $where
            Write-Step "自动设置 LIBCLANG_PATH=$env:LIBCLANG_PATH"
        }
    }
    if (-not $env:LIBCLANG_PATH) {
        Write-Warning "没找到 libclang.dll。若 bindgen 报错，装 LLVM：winget install LLVM.LLVM"
    }
}

# ---- MSVC 环境（目标架构） ---------------------------------------------
# 编 aarch64-pc-windows-msvc 时，C 依赖（rusqlite 的 vendored sqlcipher →
# vendored OpenSSL）由 cc crate 编译，它要的是**目标架构**的 cl.exe：
#   * arm64 的 cl.exe 在 VC\Tools\MSVC\<ver>\bin\Hostx64\arm64\ 下，
#     来自「MSVC v143 ARM64 生成工具」组件；
#   * 没告诉 cc 它在哪，cc 会退去找 clang，然后报
#     「error occurred in cc-rs: failed to find tool "clang": program not found」。
# 所以这里导入 vcvarsall 的环境，并把 CC / AR / RANLIB 钉到目标架构的编译器。
$TargetArch = if ($Arch -eq 'arm64') { 'arm64' } else { 'amd64' }
$TripleKey = $Triple.Replace('-', '_')

function Get-Vswhere {
    foreach ($base in @(${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
        if (-not $base) { continue }
        $p = Join-Path $base 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path $p) { return $p }
    }
    return $null
}

# 找任意一台带 C++ 生成工具的 VS（不按目标架构过滤：ARM64 生成工具是
# 「使用 C++ 的桌面开发」之外的单个组件，按它过滤会把好机器判成没装）。
function Find-VsWithCpp {
    $vswhere = Get-Vswhere
    if (-not $vswhere) { return $null }
    $installs = @(& $vswhere -all -products * -prerelease `
        -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
        -property installationPath)
    if (-not $installs) {
        $installs = @(& $vswhere -all -products * -prerelease `
            -requires Microsoft.VisualStudio.Component.VC.Tools.ARM64 `
            -property installationPath)
    }
    foreach ($install in $installs) {
        if (-not $install) { continue }
        if (Test-Path (Join-Path $install 'VC\Auxiliary\Build\vcvarsall.bat')) { return $install }
    }
    return $null
}

function Get-ClPath {
    $p = (& cmd /c 'where cl.exe 2>nul' | Select-Object -First 1)
    if ($p -and (Test-Path $p)) { return $p }
    $cmd = Get-Command cl.exe -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source -and (Test-Path $cmd.Source)) { return $cmd.Source }
    return $null
}

$vsInstall = Find-VsWithCpp
if (-not $vsInstall) {
    Write-Error @"
找不到带 C++ 生成工具的 Visual Studio。

装 VS2022 Build Tools（管理员 PowerShell）：
  winget install Microsoft.VisualStudio.2022.BuildTools
  .\vs_BuildTools.exe --quiet --wait --norestart --nocache --installPath C:\BT2022 ``
      --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended

ARM64 目标还需要额外的「MSVC v143 ARM64 生成工具」组件：
  .\vs_BuildTools.exe --modify --installPath C:\BT2022 ``
      --add Microsoft.VisualStudio.Component.VC.Tools.ARM64
"@
}
$vcvarsAll = Join-Path $vsInstall 'VC\Auxiliary\Build\vcvarsall.bat'
# vcpkg：vcvarsall 会把 VCPKG_ROOT 改成 VS 自带的那个（`<VS>\VC\vcpkg`，
# 只有清单模式、也没装过 openssl/zlib），所以导入前先记下用户自己的根；
# 否则 build.rs 会把链接搜索路径指到空目录，最后报 LNK1181 找不到 zlib.lib。
$VcpkgRoot = $env:VCPKG_ROOT
if (-not $VcpkgRoot -and (Test-Path 'C:\dev\vcpkg\vcpkg.exe')) { $VcpkgRoot = 'C:\dev\vcpkg' }
Write-Step "导入 MSVC 环境：$vcvarsAll $TargetArch"
$envLines = & cmd /c "`"$vcvarsAll`" $TargetArch >nul 2>&1 && set"
foreach ($line in @($envLines)) {
    if ($line -match '^([^=]+)=(.*)$') {
        Set-Item -Path ("env:" + $Matches[1]) -Value $Matches[2] -ErrorAction SilentlyContinue
    }
}
if ($VcpkgRoot) {
    $env:VCPKG_ROOT = $VcpkgRoot
    # vcvarsall 可能还带出 VCPKG_TARGET_TRIPLET（VS 默认值），而 build.rs 会
    # 优先用它——不清掉就会去查 installed\<别的三元组>\lib，最后报 LNK1181 找不到 zlib.lib。
    # 这里显式钉成目标架构的静态三元组。
    $env:VCPKG_TARGET_TRIPLET = "$Arch-windows-static"
    Write-Step "vcpkg：$VcpkgRoot（三元组 $($env:VCPKG_TARGET_TRIPLET)）"
    $vcpkgLib = Join-Path $VcpkgRoot "installed\$($env:VCPKG_TARGET_TRIPLET)\lib"
    $hasZlib = @('zlib.lib', 'libzs.lib', 'zs.lib', 'zlibstatic.lib') | Where-Object { Test-Path (Join-Path $vcpkgLib $_) }
    if (-not $hasZlib) {
        Write-Error @"
在 $vcpkgLib 里找不到 zlib 静态库（zlib.lib / libzs.lib / zs.lib / zlibstatic.lib）。

先运行一次依赖脚本装 OpenSSL / zlib 静态库，再重试：
  pwsh -ExecutionPolicy Bypass -File scripts\install-deps-windows.ps1
"@
    }
} else {
    Write-Warning "没有设置 VCPKG_ROOT，OpenSSL / zlib 的静态库可能找不到；请先运行 scripts\install-deps-windows.ps1。"
}

$cl = Get-ClPath
# cc crate（通过 find-msvc-tools）认的是「**当前 VS 环境**」：
#   * `VSCMD_ARG_TGT_ARCH` 必须与目标架构一致（arm64 / amd64）；
#   * PATH 里得有对应架构的 cl.exe（VS2019+ 在 bin\Hostx64\<arch>\ 下）。
# 两者对不上时它找不到 MSVC 编译器，就退回找 clang，于是报
# 「failed to find tool "clang": program not found」。
$ArchDir = if ($Arch -eq 'arm64') { 'arm64' } else { 'x64' }
Write-Step "VSCMD_ARG_TGT_ARCH=$($env:VSCMD_ARG_TGT_ARCH)"
if ($env:VSCMD_ARG_TGT_ARCH -ne $TargetArch -or ($cl -and $cl -notmatch "\\$ArchDir\\")) {
    $msvcRoot = Join-Path $vsInstall 'VC\Tools\MSVC'
    $ver = Get-ChildItem $msvcRoot -Directory -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    $archDir = if ($ver) { Join-Path $ver.FullName "bin\Hostx64\$ArchDir" } else { $null }
    $archCl = if ($archDir) { Join-Path $archDir 'cl.exe' } else { $null }
    if ($archCl -and (Test-Path $archCl)) {
        Write-Step "改用 $ArchDir 编译器：$archCl"
        $cl = $archCl
        $env:Path = "$archDir;$env:Path"
        # find-msvc-tools 用它判断「当前环境是不是目标架构」，必须一起改
        $env:VSCMD_ARG_TGT_ARCH = $TargetArch
    } elseif ($ArchDir -eq 'arm64') {
        Write-Error @"
找不到 ARM64 的 cl.exe（$msvcRoot\*\bin\Hostx64\arm64\cl.exe）。

ARM64 生成工具是「使用 C++ 的桌面开发」之外的**单个组件**，要单独装：
  .\vs_BuildTools.exe --modify --installPath C:\BT2022 ``
      --add Microsoft.VisualStudio.Component.VC.Tools.ARM64
"@
    }
}
if (-not $cl) {
    Write-Error "导入 MSVC 环境后仍找不到 cl.exe。目标 $TargetArch。"
}

$toolDir = Split-Path -Parent $cl
# cc crate（编 vendored OpenSSL / sqlcipher 用）认这些带目标三元组的环境变量。
# 它对大小写与连字符的写法都试一遍，所以三种写法都设上，别指望只设一种就够。
foreach ($variant in @($TripleKey, $TripleKey.ToUpperInvariant())) {
    Set-Item -Path ("env:CC_{0}" -f $variant) -Value $cl -ErrorAction SilentlyContinue
    Set-Item -Path ("env:AR_{0}" -f $variant) -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
    Set-Item -Path ("env:RANLIB_{0}" -f $variant) -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
}
# 再兜一层：cc 在交叉编译时也会看 TARGET_CC / TARGET_AR / TARGET_RANLIB，
# 这三个只作用于「目标」编译，正好覆盖 vendored OpenSSL 那种活。
Set-Item -Path 'env:TARGET_CC' -Value $cl -ErrorAction SilentlyContinue
Set-Item -Path 'env:TARGET_AR' -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
Set-Item -Path 'env:TARGET_RANLIB' -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
# 最后兜底：cc crate 对 msvc 目标有时只认不带前缀的 CC（实测报
# 「failed to find tool "clang"」时就是这条没走到目标架构的编译器）。
# 本仓库没有要为宿主目标编译的 C 代码，所以直接钉死是安全的。
Set-Item -Path 'env:CC' -Value $cl -ErrorAction SilentlyContinue
Set-Item -Path 'env:AR' -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
Set-Item -Path 'env:RANLIB' -Value (Join-Path $toolDir 'lib.exe') -ErrorAction SilentlyContinue
$linker = Join-Path $toolDir 'link.exe'
if (Test-Path $linker) {
    Set-Item -Path ("env:CARGO_TARGET_{0}_LINKER" -f $TripleKey.ToUpperInvariant()) -Value $linker
}
Write-Step "C 编译器：$cl"
Write-Step ("环境变量：CC_{0} / TARGET_CC / AR / RANLIB 已设置" -f $TripleKey)

# 自检：用这个编译器编一个空 C 文件。工具链不对的话在这里就炸，
# 比等 cargo 跑到一半才报「failed to find tool clang」好定位得多。
$probe = Join-Path $env:TEMP 'daisy-cc-probe.c'
$probeObj = Join-Path $env:TEMP 'daisy-cc-probe.obj'
Set-Content -Path $probe -Value 'int main(void) { return 0; }' -Encoding ASCII
$probeOut = & $cl /nologo /c $probe "/Fo:$probeObj" 2>&1 | Out-String
if ($LASTEXITCODE -ne 0) {
    Write-Error @"
C 编译器自检失败（$cl）：
$probeOut

多半是环境没切到目标架构。手工做法：
  cmd /c '"$vcvarsAll" $TargetArch && set' > %TEMP%\daisy-env.txt
  Get-Content %TEMP%\daisy-env.txt | %% { if (\$_ -match '^([^=]+)=(.*)\$') { Set-Item -Path ("env:" + \$Matches[1]) -Value \$Matches[2] -ErrorAction SilentlyContinue } }
"@
}
Write-Step "C 编译器自检通过"

# ---- ARM64 还需要 clang -------------------------------------------------
# ring 0.17（rustls 的依赖）在 Windows ARM64 上**强制**用 clang 编 C/汇编：
#   build.rs: if target.os == WINDOWS && target.arch == AARCH64 && !compiler.is_like_clang()
#               { c.compiler("clang"); }
# 所以 clang.exe 必须在 PATH 上。LLVM 安装后默认不会把自己加进 PATH，
# 必须由脚本补进去，否则报「failed to find tool "clang"」。
if ($Arch -eq 'arm64') {
    $clang = $null
    $cmd = Get-Command clang.exe -ErrorAction SilentlyContinue
    if ($cmd) { $clang = $cmd.Source }
    if (-not $clang) {
        $candidates = @()
        if ($env:LIBCLANG_PATH) { $candidates += (Join-Path $env:LIBCLANG_PATH 'clang.exe') }
        $candidates += 'C:\Program Files\LLVM\bin\clang.exe'
        $candidates += (Join-Path $vsInstall 'VC\Tools\Llvm\bin\clang.exe')
        $candidates += (Join-Path $vsInstall 'VC\Tools\Llvm\arm64\bin\clang.exe')
        $candidates += (Join-Path $vsInstall 'VC\Tools\Llvm\x64\bin\clang.exe')
        foreach ($c in $candidates) {
            if ($c -and (Test-Path $c)) { $clang = $c; break }
        }
    }
    if (-not $clang) {
        Write-Error @"
ARM64 目标需要 clang（ring 在 Windows ARM64 上强制用 clang 编译），但没找到 clang.exe。

装 LLVM（自带 clang）：
  winget install LLVM.LLVM
或者在 VS Installer 里勾选「C++ Clang Compiler for Windows」组件：
  .\vs_BuildTools.exe --modify --installPath "$vsInstall" ``
      --add Microsoft.VisualStudio.Component.VC.Llvm.Clang
"@
    }
    $clangDir = Split-Path -Parent $clang
    if ($env:Path -notlike "$clangDir;*") { $env:Path = "$clangDir;$env:Path" }
    Write-Step "clang：$clang"
}

# ---- ARM64：规避 MSVC 14.51/14.52 的 __chkstk 代码生成 bug -----------------
# OpenSSL 的 VC-WIN64-ARM 配置带 `/Gs0`（每个函数都插 `__chkstk` 探测栈）。
# VS2026 的 MSVC 14.51/14.52 在 ARM64 上会把 `bl __chkstk` 发在保存返回地址
# （x30）之前：bl 先把 x30 改写掉，函数返回时跳回自己的序言，SP 跑飞后
# 触发 0xc0000005，TLS 握手必崩（openssl/openssl#26239，实测崩在
# ssl/statem/extensions.c:747 的 tls_parse_all_extensions；OrcaSlicer 也踩到
# 同款并已修）。MSVC 会先处理命令行，再追加 `_CL_` 里的选项、后写生效，
# 所以设 `_CL_=/Gs4096` 就能覆盖掉 OpenSSL 配置里的 `/Gs0`。
if ($Arch -eq 'arm64') {
    $env:_CL_ = '/Gs4096'
    $profileRoot = Join-Path $Root "target\$Triple\$Profile"
    $stamp = Join-Path $profileRoot 'openssl-gs4096.stamp'
    if (-not (Test-Path $stamp)) {
        $buildDir = Join-Path $profileRoot 'build'
        $removed = 0
        if (Test-Path $buildDir) {
            Get-ChildItem $buildDir -Directory -Filter 'openssl-sys-*' -ErrorAction SilentlyContinue |
                ForEach-Object {
                    Remove-Item -Recurse -Force $_.FullName -ErrorAction SilentlyContinue
                    $removed++
                }
        }
        if ($removed -gt 0) {
            Write-Step "ARM64 OpenSSL 需要重编（$removed 个 openssl-sys 构建目录，改用 /Gs4096）"
        }
    }
    Write-Step "ARM64 编译选项：_CL_=/Gs4096（规避 MSVC ARM64 __chkstk bug）"
}

$cargoArgs = @('build', '-p', 'daisy-app', '--target', $Triple)
if (-not $DebugBuild) { $cargoArgs += '--release' }

Write-Step "cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { Write-Error "构建失败" }
if ($Arch -eq 'arm64') {
    # 构建成功后再落标记：失败时下次仍会清掉 openssl-sys 重编
    $profileRoot = Join-Path $Root "target\$Triple\$Profile"
    New-Item -ItemType Directory -Path $profileRoot -Force | Out-Null
    New-Item -ItemType File -Path (Join-Path $profileRoot 'openssl-gs4096.stamp') -Force | Out-Null
}

Write-Step "整理产物到 $Stage"
if (Test-Path $Stage) {
    # 上一次跑完的 daisy.exe 还开着时，Windows 会锁住这个目录，
    # Remove-Item 抛的是一句「Cannot access the file ... in use」，
    # 看不出该干什么。这里把话说明白。
    try {
        Remove-Item -Recurse -Force $Stage -ErrorAction Stop
    } catch {
        Write-Error "清不掉 $Stage —— 里面的 daisy.exe 多半还在运行。先关掉 Daisy 再重跑本脚本。"
    }
}
New-Item -ItemType Directory -Path $Stage -Force | Out-Null

$exe = Join-Path $Root "target\$Triple\$Profile\daisy-app.exe"
if (-not (Test-Path $exe)) { Write-Error "找不到 $exe" }
# 名字统一成 daisy.exe：资源管理器里显示的名字就是文件名，不要留 -app 尾巴
Copy-Item $exe (Join-Path $Stage 'daisy.exe')

foreach ($extra in @('README.md', 'LICENSE')) {
    $path = Join-Path $Root $extra
    if (Test-Path $path) { Copy-Item $path $Stage }
}

Write-Step "打 zip：$Zip"
if (Test-Path $Zip) { Remove-Item -Force $Zip }
Compress-Archive -Path (Join-Path $Stage '*') -DestinationPath $Zip

Write-Step "完成"
Write-Host "  可执行：$Stage\daisy.exe"
# Write-Host 没有 -f 参数：`"...{0}" -f x` 必须先算成一个字符串再交给它，
# 否则 PowerShell 把 `-f` 和后面的括号当成两个多余的位置参数，脚本以退出码 1 收场
# （包其实已经打好了，只有最后一行报 ParameterBindingException）。
Write-Host ("  压缩包：{0}（{1:N1} MB）" -f $Zip, ((Get-Item $Zip).Length / 1MB))
Write-Host ""
Write-Host "  自检建议：" -ForegroundColor Yellow
Write-Host "    1. 双击 daisy.exe 不应出现黑色控制台窗口"
Write-Host "    2. 资源管理器里应显示 Daisy 图标（不是白纸）"
Write-Host "    3. 首次运行后 %APPDATA%\Daisy 下应有 daisy.db 与 key.bin"
