# ============================================================================
# QuickMeet 应用场景一键运行器
# 用法: powershell -ExecutionPolicy Bypass -File scripts\scenarios\run-all.ps1 [-Scenario <n>] [-NoTls]
#
# 不带参数: 列出 9 大场景与启动方式。
# -Scenario 1..9: 直接运行对应场景脚本（等价于运行 scenario-XX-*.ps1）。
# -NoTls: 场景 2/4/5/7/8/9 关闭 WSS 强制（仅本地联调；生产必须保留 TLS）。
# ============================================================================
param(
    [int]$Scenario = 0,
    [switch]$NoTls
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$scenarios = @(
    @{ n = 1; name = "1:1 点对点互通验证"; script = "scenario-01-p2p-interop.ps1";  toml = "scenario-01.toml" },
    @{ n = 2; name = "多人会议 SFU 转发";   script = "scenario-02-sfu-meeting.ps1"; toml = "scenario-02.toml" },
    @{ n = 3; name = "多人会议 MCU 混流";   script = "scenario-03-mcu-mix.ps1";      toml = "scenario-03.toml" },
    @{ n = 4; name = "屏幕共享/白板/投票";  script = "scenario-04-collab.ps1";       toml = "scenario-04.toml" },
    @{ n = 5; name = "SIP 电话互通(预留)";  script = "scenario-05-sip-bridge.ps1";   toml = "scenario-05.toml" },
    @{ n = 6; name = "集群横向扩展";        script = "scenario-06-cluster.ps1";      toml = "scenario-06.toml" },
    @{ n = 7; name = "录制 + AI 纪要";      script = "scenario-07-record-ai.ps1";    toml = "scenario-07.toml" },
    @{ n = 8; name = "外网穿透接入";        script = "scenario-08-nat-penetration.ps1"; toml = "scenario-08.toml" },
    @{ n = 9; name = "E2EE 加密会议";       script = "scenario-09-e2ee.ps1";         toml = "scenario-09.toml" }
)

if ($Scenario -ge 1 -and $Scenario -le 9) {
    $s = $scenarios | Where-Object { $_.n -eq $Scenario }
    $script = Join-Path $PSScriptRoot $s.script
    if ($NoTls) {
        $env:QM_AUTH_TLS_ENABLED = "false"
    }
    Write-Host "== 运行场景 $($s.n)：$($s.name) ==" -ForegroundColor Cyan
    & $script
    exit $LASTEXITCODE
}

Write-Host "QuickMeet 应用场景一键运行器" -ForegroundColor Cyan
Write-Host "用法: run-all.ps1 [-Scenario <1..9>] [-NoTls]`n"
Write-Host ("{0,-4}{1,-24}{2}" -f "No.", "场景", "脚本") -ForegroundColor Gray
foreach ($s in $scenarios) {
    Write-Host ("{0,-4}{1,-24}{2}" -f $s.n, $s.name, $s.script)
}
Write-Host "`n每个场景的配置示例见: scripts\scenarios\config\scenario-0X.toml" -ForegroundColor DarkGray
Write-Host "例: run-all.ps1 -Scenario 3   # MCU 混流" -ForegroundColor DarkGray
