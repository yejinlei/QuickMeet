# ============================================================================
# 场景六：集群横向扩展（NATS）
# 用途：本机启动一个集群节点，连接 NATS（127.0.0.1:4222 sidecar），
#       运行心跳/调度/故障迁移循环（QM-006）。
#
# 多节点：用环境变量 QM_CLUSTER_NODE_ID / QM_CLUSTER_ADVERTISED_ADDR /
#        QM_CLUSTER_PORT 区分每台。判死窗口 = 心跳 5s × 判死 2 次 = 10s；
#       故障迁移 10s；新节点加入 30s。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-06-cluster.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"
$NODE_ID = "node-1"
$NATS_SERVER = "127.0.0.1"      # 本机 NATS sidecar；docker-compose 里用 qm-nats
$ADVERTISED = "${BIND}:8080"    # 对外通告媒体地址，多节点必须不同

Write-Host "== 场景六：集群横向扩展（NATS） ==" -ForegroundColor Cyan
Assert-QMTool -Name "nats-server" -Hint "先启动 NATS: nats-server -p 4222；或用 docker run -p 4222:4222 nats:2.10.21-alpine"

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST        = $BIND
    QM_CLUSTER_SERVER           = $NATS_SERVER
    QM_CLUSTER_PORT             = "4222"
    QM_CLUSTER_CLUSTER_ID       = "quickmeet"
    QM_CLUSTER_NODE_ID          = $NODE_ID
    QM_CLUSTER_ADVERTISED_ADDR  = $ADVERTISED
    QM_CLUSTER_NODE_ROLE        = "full"
    QM_CLUSTER_HEARTBEAT_SECS   = "5"
    QM_CLUSTER_UNHEALTHY_MISSES = "2"
}

Write-Host "`n节点: $NODE_ID | NATS: ${NATS_SERVER}:4222 | 通告: $ADVERTISED" -ForegroundColor Green
Write-Host "命令: $bin --cluster --bind $BIND" -ForegroundColor DarkGray
Write-Host "扩容: 另开终端，改 NODE_ID / ADVERTISED 后重复本脚本。" -ForegroundColor DarkGray

& $bin --cluster --bind $BIND
exit $LASTEXITCODE
