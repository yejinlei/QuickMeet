# ============================================================================
# 场景二：多人会议（SFU 默认转发）
# 用途：服务端 SFU 转发主路径（Simulcast 三层自适应 / Dynacast / NACK/FEC / GCC）。
#
# 注意：信令模式默认拒绝启动，除非 [auth.tls] enabled=true（WSS 强制约束）。
#       本项目当前 CLI 没有 --no-tls 开关，本地联调请用环境变量
#       QM_AUTH_TLS_ENABLED=true 走自动自签证书，或配置 [auth.tls]。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-02-sfu-meeting.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"      # 内网绑定地址；本机没有该网卡就改成 127.0.0.1
$USE_TLS = $true             # 信令强制 WSS：默认开（自动自签证书）

Write-Host "== 场景二：多人会议（SFU 默认） ==" -ForegroundColor Cyan
Write-Host "绑定 $BIND"

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

$envMap = @{
    QM_NETWORK_BIND_HOST = $BIND
}
if ($USE_TLS) {
    $envMap["QM_AUTH_TLS_ENABLED"] = "true"       # 走自动自签证书，满足 WSS 强制约束
    $envMap["QM_AUTH_TLS_SELF_SIGNED_CN"] = "QuickMeet Signaling"
}
Set-QMEnv -Map $envMap

Write-Host "`n浏览器打开会议室: http://${BIND}:8083/meet" -ForegroundColor Green
Write-Host "（ICE 网关端口 = 信令端口 8081 + 2 = 8083）" -ForegroundColor DarkGray
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray

& $bin --signal --bind $BIND
exit $LASTEXITCODE
