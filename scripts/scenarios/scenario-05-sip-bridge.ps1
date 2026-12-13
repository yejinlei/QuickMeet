# ============================================================================
# 场景五：SIP 电话互通（预留）
# 用途：qm-signaling::sip_bridge 信令层预留（sip-dial / sip-hangup -> SipCall 状态机）。
#       当前无生产呼叫路径，仅启动信令服务承载 SIP 信令消息。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-05-sip-bridge.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"

Write-Host "== 场景五：SIP 电话互通（预留） ==" -ForegroundColor Cyan
Write-Host "注意：sip_bridge 为信令层预留，暂无生产呼叫路径。" -ForegroundColor Yellow

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST = $BIND
    QM_AUTH_TLS_ENABLED  = "true"
}

Write-Host "`n信令服务承载 SIP 信令（sip-dial / sip-hangup）: http://${BIND}:8081/" -ForegroundColor Green
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray

& $bin --signal --bind $BIND
exit $LASTEXITCODE
