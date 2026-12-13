# ============================================================================
# 场景三：多人会议（MCU 混流，--mcu）
# 用途：服务端把 N 路输入合成单路输出，客户端只收一条视频轨。
#
# 前提：
#   - ffmpeg 在 PATH（可用 QM_FFMPEG 指定路径）；
#   - --mcu 仅在 --interop 模式下生效（见 main.rs feature 门控）；
#   - --features webrtc 必加。
#
# MCU 输入 UDP:16000/16002…，输出单路合成流 UDP:16500。
#
# 运行：
#   powershell -ExecutionPolicy Bypass -File scripts\scenarios\scenario-03-mcu-mix.ps1
# ============================================================================
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

$BIND = "127.0.0.1"
$ROOM = "mcu"
$STREAM = "camera"
$DURATION = 120

Write-Host "== 场景三：多人会议（MCU 混流） ==" -ForegroundColor Cyan
Assert-QMTool -Name "ffmpeg" -Hint "安装 ffmpeg 并加入 PATH，或设置 QM_FFMPEG 指向 ffmpeg 可执行文件。"

Invoke-QMBuild -WebRTC
$bin = Get-QMBin -WebRTC

Write-Host "`n浏览器打开: http://${BIND}:8083/ （MCU 会话验证页）" -ForegroundColor Green
Write-Host "命令: $bin --bind $BIND --interop --room $ROOM --stream $STREAM --duration $DURATION --mcu" -ForegroundColor DarkGray
Write-Host "观察: MCU 输出帧计数应持续增长；若 out_frames 为 0，见用户手册 §8『MCU 不产帧』。" -ForegroundColor Yellow

& $bin --bind $BIND --interop --room $ROOM --stream $STREAM --duration $DURATION --mcu
exit $LASTEXITCODE
