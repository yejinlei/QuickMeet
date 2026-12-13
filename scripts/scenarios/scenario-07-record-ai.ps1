# ============================================================================
# 场景七：录制 + AI 纪要
# 用途：启用 AI 能力（本地硅基流动接口），启动信令承载录制（EgressJob）与纪要。
#
# 硬约束：ai.base_url 必须是本地/内网地址，公网会报错
#         "ai_base_url must point to a local or private LAN SiliconFlow endpoint"。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-07-record-ai.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "192.168.0.10"
$AI_URL = "http://127.0.0.1:3000/v1"   # 本地硅基流动接口，必须内网

Write-Host "== 场景七：录制 + AI 纪要 ==" -ForegroundColor Cyan

Invoke-QMBuild -WebRTC -Release
$bin = Get-QMBin -WebRTC -Release

Set-QMEnv -Map @{
    QM_NETWORK_BIND_HOST = $BIND
    QM_AUTH_TLS_ENABLED  = "true"
    QM_AI_ENABLED        = "true"
    QM_AI_BASE_URL       = $AI_URL
    QM_AI_TIMEOUT_MS     = "30000"
    QM_STORAGE_DATA_DIR  = "./data/meetings"
}

Write-Host "`nAI 接口: $AI_URL（必须本地/内网）" -ForegroundColor Green
Write-Host "会议数据落盘: ./data/meetings（EgressJob 启动录制任务）" -ForegroundColor Green
Write-Host "命令: $bin --signal --bind $BIND" -ForegroundColor DarkGray

& $bin --signal --bind $BIND
exit $LASTEXITCODE
