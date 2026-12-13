# ============================================================================
# 场景八：外网穿透接入（STUN/TURN/QuickRelay）
# 用途：跨 NAT 接入。配置 [ice] 段 + 运行期 env（QM_PUBLIC_IP / QM_UDP_PORT_*）。
#
# 本脚本做两件事：
#   1. 生成一个内网穿透配置示例 TOML（stun/turn + 运行期 env 说明）；
#   2. 启动信令服务，注入 STUN/TURN 与公网 IP。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-08-nat-penetration.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"
$PUBLIC_IP = "120.48.95.95"        # 修改为你的公网 IP（1:1 EIP 或端口映射）
$STUN = "stun:192.168.0.100:3478"
$TURN = "turn:192.168.0.100:3478?transport=udp"
$TURN_USER = "quickmeet"
$TURN_PASS = "turn-secret"

Write-Host "== 场景八：外网穿透接入（STUN/TURN/QuickRelay） ==" -ForegroundColor Cyan

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST = $BIND
    QM_AUTH_TLS_ENABLED  = "true"
    QM_PUBLIC_IP         = $PUBLIC_IP
    QM_UDP_PORT_MIN      = "50000"
    QM_UDP_PORT_MAX      = "50100"
    QM_ICE_STUN_URLS     = ('["' + $STUN + '"]')
    QM_ICE_TURN_URLS     = ('["' + $TURN + '"]')
    QM_ICE_TURN_USERNAME = $TURN_USER
    QM_ICE_TURN_CREDENTIAL = $TURN_PASS
    QM_ICE_FORCE_RELAY   = "false"
}

Write-Host "`n公网 IP: $PUBLIC_IP" -ForegroundColor Green
Write-Host "STUN: $STUN | TURN: $TURN" -ForegroundColor Green
Write-Host "UDP 端口段: 50000-50100" -ForegroundColor Green
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray
Write-Host "如需强制中继，设置 QM_ICE_FORCE_RELAY=true（严格防火墙场景）。" -ForegroundColor Yellow

& $bin --signal --bind $BIND
exit $LASTEXITCODE
