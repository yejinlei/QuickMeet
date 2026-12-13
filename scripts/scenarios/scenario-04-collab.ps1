# ============================================================================
# 场景四：屏幕共享 / 白板 / 投票
# 用途：启动信令 + ICE 网关，配合 web/room/index.html 内置 UI 使用
#       屏幕共享（screen-share 信令 + H.264）、白板（whiteboard 信令）、
#       投票/举手/表情（collab 信令）。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-04-collab.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"

Write-Host "== 场景四：屏幕共享 / 白板 / 投票 ==" -ForegroundColor Cyan

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST = $BIND
    QM_AUTH_TLS_ENABLED  = "true"
}

Write-Host "`n浏览器打开完整会议室: http://${BIND}:8083/meet" -ForegroundColor Green
Write-Host "  - 屏幕共享: 选择 screen-share + H.264（--stream screen）"
Write-Host "  - 白板: whiteboard 信令（draw/erase/clear/undo）"
Write-Host "  - 投票/举手/表情: collab 信令（web/room/index.html 内置 UI）"
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray

& $bin --signal --bind $BIND
exit $LASTEXITCODE
