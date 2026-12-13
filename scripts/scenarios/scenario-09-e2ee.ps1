# ============================================================================
# 场景九：E2EE 加密会议
# 用途：SDK 侧开关（web/sdk/quickmeet-sdk.js），qm-sfu::e2ee 密文透传，
#       Ratchet 密钥链。服务端只透传密文，不参与加解密。
#
# 本脚本启动信令 + ICE 网关（承载加密 RTP 透传），E2EE 开关在浏览器 SDK。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-09-e2ee.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"

Write-Host "== 场景九：E2EE 加密会议 ==" -ForegroundColor Cyan

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST = $BIND
    QM_AUTH_TLS_ENABLED  = "true"
}

Write-Host "`n浏览器打开会议室，SDK 内启用 E2EE（Insertable Streams 钩子）:" -ForegroundColor Green
Write-Host "  http://${BIND}:8083/meet" -ForegroundColor Green
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray
Write-Host "说明: 服务端密文透传，密钥链在客户端 SDK（Ratchet 轮换）。" -ForegroundColor DarkGray

& $bin --signal --bind $BIND
exit $LASTEXITCODE
