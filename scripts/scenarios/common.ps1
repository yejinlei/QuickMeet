# ============================================================================
# QuickMeet 场景脚本公共库（PowerShell）
# 被 scripts/scenarios/scenario-*.ps1 引用，不要单独执行。
#
# 提供：
#   Get-QMRoot         项目根目录（仓库根）
#   Invoke-QMBuild     按需构建 qm-demo（-WebRTC 时加 --features webrtc）
#   Get-QMBin          定位 target/{release|debug}/qm-demo.exe
#   Set-QMEnv          批量设置 QM_* 环境变量（覆盖配置，优先级最高）
#   Assert-QMTool      检查外部命令（ffmpeg 等）是否在 PATH
#
# 配置优先级（回忆）：代码默认 < config/default.toml < config/local.json < 环境变量 QM_*
# 所以脚本一律用环境变量覆盖，无需改任何配置文件。
# ============================================================================

$script:QM_ROOT = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

function Get-QMRoot {
    return $script:QM_ROOT
}

# 批量写入 QM_* 环境变量，只对本次进程生效（不改系统/配置文件）。
function Set-QMEnv {
    param(
        [Parameter(Mandatory = $true)][hashtable]$Map
    )
    foreach ($k in $Map.Keys) {
        Set-Item -Path "env:$k" -Value ([string]$Map[$k])
    }
}

# 构建 qm-demo。 -WebRTC 走 --features webrtc（需要 MSVC 工具链）。
function Invoke-QMBuild {
    param(
        [switch]$WebRTC,
        [switch]$Release
    )
    $buildArgs = @("build")
    if ($Release) { $buildArgs += "--release" }
    if ($WebRTC) { $buildArgs += "--features"; $buildArgs += "webrtc" }
    $buildArgs += "-p"; $buildArgs += "qm-demo"

    Push-Location $script:QM_ROOT
    try {
        Write-Host "==> cargo $($buildArgs -join ' ')" -ForegroundColor DarkCyan
        cargo @buildArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build 失败（退出码 $LASTEXITCODE）"
        }
    }
    finally {
        Pop-Location
    }
}

# 返回 qm-demo 可执行文件完整路径（不保证存在，调用前先 Invoke-QMBuild）。
function Get-QMBin {
    param(
        [switch]$WebRTC,
        [switch]$Release
    )
    $dir = if ($Release) { "release" } else { "debug" }
    $name = if ($IsWindows) { "qm-demo.exe" } else { "qm-demo" }
    return (Join-Path $script:QM_ROOT "target\$dir\$name")
}

# 检查外部命令是否在 PATH；不存在则提示并退出。
function Assert-QMTool {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [string]$Hint = ""
    )
    $found = Get-Command $Name -ErrorAction SilentlyContinue
    if (-not $found) {
        Write-Host "缺少命令: $Name" -ForegroundColor Red
        if ($Hint) { Write-Host "  $Hint" -ForegroundColor Yellow }
        exit 2
    }
}
