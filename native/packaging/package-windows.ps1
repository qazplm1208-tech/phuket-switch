#requires -Version 5.1
<#
.SYNOPSIS
    离线构建或复用已构建的 Windows x64 程序，生成当前用户 NSIS 包和完整便携版。
#>
[CmdletBinding()]
param(
    [string] $BinDir,
    [string] $OutputDir,
    [string] $VendorDir,
    [string] $RuntimeDir,
    [string] $MakeNsis,
    [string] $SevenZip,
    [string] $Python,
    [switch] $SkipBuild,
    [switch] $TestOnlyPlaceholder
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$native = Split-Path -Parent $PSScriptRoot
$root = Split-Path -Parent $native
$helper = Join-Path $PSScriptRoot 'artifacts.py'
$manifest = Join-Path $native 'Cargo.toml'

function Resolve-PackageTool([string] $Custom, [string] $Name, [string[]] $Candidates) {
    if ($Custom) {
        if (-not (Test-Path -LiteralPath $Custom -PathType Leaf)) { throw "找不到指定的 $Name 工具：$Custom" }
        return (Get-Item -LiteralPath $Custom).FullName
    }
    foreach ($candidate in $Candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Get-Item -LiteralPath $candidate).FullName
        }
    }
    $cmd = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { return $cmd.Source }
    throw "本机缺少 $Name，请安装到构建环境或通过参数指定本地路径。脚本不下载工具。"
}

function Get-PackagePath([string] $Path) {
    return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

function Invoke-PackageTool([string] $Tool, [string[]] $Arguments) {
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) { throw "打包工具执行失败：$([IO.Path]::GetFileName($Tool))，退出码 $LASTEXITCODE。" }
}

if ($env:OS -ne 'Windows_NT') { throw '请在 Windows x64 构建机运行本脚本。' }
$pythonExe = Resolve-PackageTool $Python 'python.exe' @('C:\Python313\python.exe')
$nsisExe = Resolve-PackageTool $MakeNsis 'makensis.exe' @(
    (Join-Path $env:LOCALAPPDATA 'electron-builder\Cache\nsis-3.0.4.1\nsis-3.0.4.1-1mx3n\Bin\makensis.exe'),
    'C:\Program Files (x86)\NSIS\makensis.exe',
    'C:\Program Files\NSIS\makensis.exe'
)
$zipExe = Resolve-PackageTool $SevenZip '7z.exe' @('C:\Program Files\7-Zip\7z.exe')
$version = Invoke-PackageTool $pythonExe @('-X','utf8','-B', $helper, 'version')
if (-not $version) { throw '无法确定 Cargo 软件版本。' }
if (-not $VendorDir) { $VendorDir = Join-Path $root 'vendor\ffmpeg\win-x64' }
if (-not $OutputDir) { $OutputDir = Join-Path $root ".desktop\native\packages\win-x64\$version" }
$output = Get-PackagePath $OutputDir
$vendor = Get-PackagePath $VendorDir
if ($TestOnlyPlaceholder) {
    $specRoot = [IO.Path]::GetFullPath((Join-Path $root '.desktop\native\package-spec')).TrimEnd('\') + '\'
    if (-not $SkipBuild -or -not $output.StartsWith($specRoot,[StringComparison]::OrdinalIgnoreCase)) {
        throw '测试占位仅限 -SkipBuild 且输出到 .desktop/native/package-spec 的子目录。'
    }
    Write-Warning '下载器仅使用不可执行的测试占位文本。本次输出只允许静态解包验收，不能安装、发布或合并。'
}
if (-not $SkipBuild -and $BinDir) { throw '使用已有二进制时请同时指定 -SkipBuild。' }
foreach ($name in @('ffmpeg.exe','ffprobe.exe')) {
    if (-not (Test-Path -LiteralPath (Join-Path $vendor $name) -PathType Leaf)) { throw "缺少本地媒体组件：$vendor\$name" }
}
# 主程序和独立下载器的装载目录不同，两侧分别部署微软 x64 可再发行运行库。
if (-not $RuntimeDir) {
    $patterns = @()
    if ($env:VCToolsRedistDir) { $patterns += Join-Path $env:VCToolsRedistDir 'x64\Microsoft.VC*.CRT' }
    $patterns += 'C:\Program Files\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT'
    $patterns += 'C:\Program Files (x86)\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT'
    $runtimes = foreach ($pattern in $patterns) {
        Get-Item -Path $pattern -ErrorAction SilentlyContinue | Where-Object {
            $_.PSIsContainer -and (Test-Path -LiteralPath (Join-Path $_.FullName 'vcruntime140.dll') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $_.FullName 'vcruntime140_1.dll') -PathType Leaf)
        }
    }
    $crt = $runtimes | Sort-Object {
        $ver = (Get-Item -LiteralPath (Join-Path $_.FullName 'vcruntime140.dll')).VersionInfo
        [Version]::new($ver.FileMajorPart,$ver.FileMinorPart,$ver.FileBuildPart,$ver.FilePrivatePart)
    } -Descending | Select-Object -First 1
    if (-not $crt) { throw '缺少 Visual C++ x64 Redist 目录，请通过 -RuntimeDir 指向已有 Microsoft.VC143.CRT。' }
    $RuntimeDir = $crt.FullName
}
$redist = Get-PackagePath $RuntimeDir
foreach ($name in @('vcruntime140.dll','vcruntime140_1.dll')) {
    if (-not (Test-Path -LiteralPath (Join-Path $redist $name) -PathType Leaf)) { throw "缺少随包运行库：$redist\$name" }
}
$target = if ($env:CARGO_TARGET_DIR) { Get-PackagePath $env:CARGO_TARGET_DIR } else { Join-Path $native 'target' }
if (-not $SkipBuild) {
    $cargo = Resolve-PackageTool '' 'cargo.exe' @()
    # 避免发行文件中的源码路径、依赖路径和 PDB 索引带出构建机用户名。
    $originalFlags = $env:CARGO_ENCODED_RUSTFLAGS
    $originalAwsFlags = $env:AWS_LC_SYS_CFLAGS_x86_64_pc_windows_msvc
    $flags = @()
    if ($originalFlags) { $flags += $originalFlags }
    elseif ($env:RUSTFLAGS) { $flags += ($env:RUSTFLAGS -split '\s+') }
    foreach ($entry in @(
        @{ Prefix = $env:USERPROFILE; Alias = 'home' },
        @{ Prefix = $root; Alias = 'workspace' },
        @{ Prefix = $env:CARGO_HOME; Alias = 'cargo' }
    )) {
        if ($entry.Prefix) { $flags += "--remap-path-prefix=$($entry.Prefix)=$($entry.Alias)" }
    }
    $flags += '-Clink-arg=/PDBALTPATH:%_PDB%'
    try {
        $env:CARGO_ENCODED_RUSTFLAGS = ($flags -join [char]31)
        # 登录加密依赖使用 MSVC 编译，Rust 的路径映射不会改写其源文件名。
        $registry = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        # aws-lc-sys 同时使用依赖的长路径和 Windows 8.3 短路径，二者不会被同一条映射命中。
        $registry = (Get-Item -LiteralPath $registry).FullName
        $fs = New-Object -ComObject Scripting.FileSystemObject
        $shortRegistry = $fs.GetFolder($registry).ShortPath
        $mapped = @($registry, $shortRegistry) | Where-Object { $_ -and $_ -notmatch '\s' } | Select-Object -Unique
        $maps = @($mapped | ForEach-Object { "/pathmap:$_=cargo" })
        if (!$maps.Count) { throw 'Cargo 目录含空格且未提供可映射的短路径，请改用无空格的 CARGO_HOME。' }
        $env:AWS_LC_SYS_CFLAGS_x86_64_pc_windows_msvc = "$originalAwsFlags /experimental:deterministic $($maps -join ' ')".Trim()
        Invoke-PackageTool $cargo @('build','--manifest-path',$manifest,'--release','--locked','--offline',
            '--target-dir',$target,'--target','x86_64-pc-windows-msvc','--bin','phuket-switch','--bin','phuket-dl')
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $originalFlags
        $env:AWS_LC_SYS_CFLAGS_x86_64_pc_windows_msvc = $originalAwsFlags
    }
    $BinDir = Join-Path $target 'x86_64-pc-windows-msvc\release'
} elseif (-not $BinDir) {
    $BinDir = Join-Path $target 'release'
}
$bin = Get-PackagePath $BinDir
$app = Join-Path $bin 'phuket-switch.exe'
if (-not (Test-Path -LiteralPath $app -PathType Leaf)) { throw "缺少主程序：$app" }
if (-not $TestOnlyPlaceholder -and -not (Test-Path -LiteralPath (Join-Path $bin 'phuket-dl.exe') -PathType Leaf)) {
    throw "缺少实际下载器：$bin\phuket-dl.exe。未生成不完整的安装包。"
}
$identity = [Diagnostics.FileVersionInfo]::GetVersionInfo($app)
if ($identity.ProductName -ne 'Phuket Switch Native' -or $identity.ProductVersion -cne $version) {
    throw "主程序产品或版本与 Cargo.toml 不一致，预期 Phuket Switch Native $version。"
}
if (-not $TestOnlyPlaceholder) {
    $dl = [Diagnostics.FileVersionInfo]::GetVersionInfo((Join-Path $bin 'phuket-dl.exe'))
    if ($dl.ProductVersion -and $dl.ProductVersion -cne $version) {
        throw "下载器的内置版本与 Cargo.toml 不一致，预期 $version。"
    }
}
foreach ($name in @("Phuket.Switch.Native.Setup.$version.exe","Phuket.Switch.Native.$version.exe","Phuket.Switch.Native.$version.zip",
        "Phuket.Switch.Native.Setup.$version.exe.blockmap","native-latest.yml","TEST-ONLY.txt")) {
    if (Test-Path -LiteralPath (Join-Path $output $name)) { throw "输出已存在，请使用新的输出目录：$name" }
}
$null = [IO.Directory]::CreateDirectory($output)
$output = (Get-Item -LiteralPath $output).FullName
$stageName = '.native-win-' + [Guid]::NewGuid().ToString('N')
$stage = Join-Path $output $stageName
$null = New-Item -Path $stage -ItemType Directory -ErrorAction Stop
$oldTemp = $env:TEMP
$oldTmp = $env:TMP
try {
    $env:TEMP = $stage
    $env:TMP = $stage
    $testing = @()
    if ($TestOnlyPlaceholder) { $testing += '--test-only' }
    $prepare = @('-X','utf8','-B',$helper,'stage-windows','--directory',$stage,'--bin-dir',$bin,'--vendor',$vendor,'--runtime',$redist) + $testing
    Invoke-PackageTool $pythonExe $prepare
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'windows.nsi') -Destination (Join-Path $stage 'windows.nsi')
    Push-Location -LiteralPath $stage
    try {
        $flags = @('/NOCONFIG','/NOCD','/INPUTCHARSET','UTF8','/V2','/WX')
        Invoke-PackageTool $nsisExe ($flags + @('windows.nsi'))
        Invoke-PackageTool $nsisExe ($flags + @('/DPORTABLE','windows.nsi'))
        $setup = "Phuket.Switch.Native.Setup.$version.exe"
        $pe = [Diagnostics.FileVersionInfo]::GetVersionInfo((Join-Path $stage $setup))
        $numeric = ($version.Split('-')[0]) + '.0'
        if ($pe.ProductName -cne 'Phuket Switch Native' -or $pe.OriginalFilename -cne $setup -or
            $pe.FileVersion -cne $version -or $pe.ProductVersion -cne $version -or
            (@($pe.FileMajorPart,$pe.FileMinorPart,$pe.FileBuildPart,$pe.FilePrivatePart) -join '.') -cne $numeric -or
            (@($pe.ProductMajorPart,$pe.ProductMinorPart,$pe.ProductBuildPart,$pe.ProductPrivatePart) -join '.') -cne $numeric) {
            throw '安装包的固定版本或产品身份与更新器的要求不符。'
        }
        foreach ($file in @("Phuket.Switch.Native.Setup.$version.exe","Phuket.Switch.Native.$version.exe","Phuket.Switch.Native.$version.zip")) {
            Write-Host "静态校验 $file"
            Invoke-PackageTool $zipExe @('t','-bso0','-bsp0','-bse1','--',$file)
        }
    } finally {
        Pop-Location
    }
    $finish = @('-X','utf8','-B',$helper,'finish','--platform','win-x64','--directory',$stage,'--output',$output) + $testing
    Invoke-PackageTool $pythonExe $finish
} finally {
    $env:TEMP = $oldTemp
    $env:TMP = $oldTmp
    # 只清理由本次脚本独占创建的空白起始目录，绝不清空输出目录。
    $current = Get-Item -LiteralPath $stage -Force -ErrorAction SilentlyContinue
    if ($current -and $current.Name -ceq $stageName -and $current.Parent.FullName -eq $output -and
        $stageName -match '^\.native-win-[0-9a-f]{32}$' -and
        -not ($current.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $current.FullName -Recurse -Force
    }
}
