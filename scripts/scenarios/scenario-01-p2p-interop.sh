#!/usr/bin/env bash
# 场景一：1:1 点对点互通验证（--interop）
# 需要 --features webrtc 编译。浏览器打开 http://127.0.0.1:8083/
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-127.0.0.1}"
ROOM="${ROOM:-vp8}"
STREAM="${STREAM:-camera}"
DURATION="${DURATION:-90}"
echo "== 场景一：1:1 点对点互通验证 | bind=$BIND room=$ROOM stream=$STREAM duration=${DURATION}s =="
echo "浏览器打开: http://${BIND}:8083/"
cd "$ROOT"
cargo build -p qm-demo --features webrtc
exec ./target/debug/qm-demo --bind "$BIND" --interop --room "$ROOM" --stream "$STREAM" --duration "$DURATION"
