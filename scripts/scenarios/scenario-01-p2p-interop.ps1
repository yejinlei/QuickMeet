# ============================================================================
# 场景一：1:1 点对点互通验证（--interop）
# 用途：验证 webrtc-rs 与浏览器互通、ICE/DTLS 建连。
#
# 需要 --features webrtc 编译；浏览器打开 http://127.0.0.1:8083/ 本地验证页。
# 网关端口 = 媒体端口 8080 + 3 = 8083。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-01-p2p-interop.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "127.0.0.1"        # 本机联调用回环即可
$ROOM = "vp8"              # 房间名（camera=VP8 / screen=H.264）
$STREAM = "camera"         # 流类型
$DURATION = 90             # 自动持续秒数

Write-Host "== 场景一：1:1 点对点互通验证 ==" -ForegroundColor Cyan
Write-Host "绑定 $BIND | 房间 $ROOM | 流 $STREAM | 时长 ${DURATION}s"

# 先构建（webrtc feature 必须），再定位二进制。
Invoke-QMBuild -WebRTC
$bin = Get-QMBin -WebRTC

Write-Host "`n浏览器打开验证页: http://${BIND}:8083/" -ForegroundColor Green
Write-Host "命令: $bin --bind $BIND --interop --room $ROOM --stream $STREAM --duration $DURATION" -ForegroundColor DarkGray

& $bin --bind $BIND --interop --room $ROOM --stream $STREAM --duration $DURATION
exit $LASTEXITCODE
