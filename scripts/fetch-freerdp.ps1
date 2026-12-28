<#
.SYNOPSIS
  拉取并解压 FreeRDP 源码到 vendor\freerdp（scripts\fetch-freerdp.sh 的 Windows 版）。

.DESCRIPTION
  为什么不用 git submodule：
    直连 GitHub 的 git 协议吞吐极低，shallow clone 十几分钟拿不到几 MB；
    改用 codeload tarball，同样的源码一分钟出头即可拿到。
    tarball 带固定 SHA256 校验，可复现性不打折。

  与 sh 版共用同一组常量（版本号 / SHA256），改一边时记得改另一边。

.EXAMPLE
  pwsh -File scripts\fetch-freerdp.ps1              # 有缓存则直接用缓存
  pwsh -File scripts\fetch-freerdp.ps1 -Force       # 强制重新下载并覆盖
#>

[CmdletBinding()]
param([switch]$Force)

$ErrorActionPreference = 'Stop'

$Version = '3.32.1'
$Sha256 = '8803dd26ec9660550252f255cf2d672a785ddd8f544bb475834993e96807c87f'
$Url = "https://codeload.github.com/FreeRDP/FreeRDP/tar.gz/refs/tags/$Version"

$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Cache = Join-Path $Root 'vendor\.cache'
$Tarball = Join-Path $Cache "freerdp-$Version.tar.gz"
$Dest = Join-Path $Root 'vendor\freerdp'

function Write-Step([string]$Message) {
    Write-Host "[fetch-freerdp] $Message"
}

if ($Force) {
    Write-Step "强制模式：清除缓存与已解压源码"
    if (Test-Path $Tarball) { Remove-Item -Force $Tarball }
    if (Test-Path $Dest) { Remove-Item -Recurse -Force $Dest }
}

New-Item -ItemType Directory -Path $Cache -Force | Out-Null

if (-not (Test-Path $Tarball)) {
    Write-Step "下载 FreeRDP $Version ..."
    # 走 cmd /c 而不是直接 & curl.exe：PowerShell 5.1 会把原生程序写到 stderr
    # 的进度条包成 ErrorRecord，本脚本开了 $ErrorActionPreference='Stop'，
    # 直接调用可能被进度输出打断。curl.exe 是 Win10 1803+ 的内置组件。
    & cmd /c "curl.exe -fL --retry 3 --retry-delay 2 -C - -o `"$Tarball`" $Url"
    if ($LASTEXITCODE -ne 0) { Write-Error "下载失败（curl 退出码 $LASTEXITCODE）" }
} else {
    Write-Step "命中缓存：$Tarball"
}

Write-Step "校验 SHA256 ..."
$Actual = (Get-FileHash -Algorithm SHA256 $Tarball).Hash.ToLowerInvariant()
if ($Actual -ne $Sha256) {
    Write-Error @"
校验失败
  期望：$Sha256
  实际：$Actual
缓存文件可能损坏，删除后重试：Remove-Item '$Tarball'
"@
}

Write-Step "解压到 vendor\freerdp ..."
if (Test-Path $Dest) { Remove-Item -Recurse -Force $Dest }
New-Item -ItemType Directory -Path $Dest -Force | Out-Null
# Win10 1803+ 自带的 tar.exe 是 bsdtar，支持 gzip 与 --strip-components
& cmd /c "tar -xzf `"$Tarball`" -C `"$Dest`" --strip-components=1"
if ($LASTEXITCODE -ne 0) { Write-Error "解压失败（tar 退出码 $LASTEXITCODE）" }

if (-not (Test-Path (Join-Path $Dest 'CMakeLists.txt'))) {
    Write-Error "解压结果异常：未在 $Dest 找到 CMakeLists.txt"
}

Write-Step "完成：$Dest"
$Size = (Get-ChildItem -Recurse -File $Dest | Measure-Object Length -Sum).Sum
Write-Step ("源码大小：{0:N1} MB" -f ($Size / 1MB))
