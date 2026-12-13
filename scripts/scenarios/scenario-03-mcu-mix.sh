#!/usr/bin/env bash
# 场景三：多人会议（MCU 混流，--mcu）
# 需要 ffmpeg 在 PATH。--mcu 仅在 --interop 模式下生效。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-127.0.0.1}"
ROOM="${ROOM:-mcu}"
STREAM="${STREAM:-camera}"
DURATION="${DURATION:-120}"
echo "== 场景三：多人会议 MCU 混流 | bind=$BIND room=$ROOM duration=${DURATION}s =="
command -v ffmpeg >/dev/null || { echo "缺少 ffmpeg（QM_FFMPEG 可指定路径）" >&2; exit 2; }
echo "浏览器打开: http://${BIND}:8083/"
cd "$ROOT"
cargo build -p qm-demo --features webrtc
exec ./target/debug/qm-demo --bind "$BIND" --interop --room "$ROOM" --stream "$STREAM" --duration "$DURATION" --mcu
