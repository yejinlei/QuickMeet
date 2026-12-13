#!/usr/bin/env bash
# 场景四：屏幕共享 / 白板 / 投票
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
echo "== 场景四：屏幕共享 / 白板 / 投票 | bind=$BIND =="
echo "浏览器打开: http://${BIND}:8083/meet"
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_AUTH_TLS_ENABLED="${QM_AUTH_TLS_ENABLED:-true}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --signal --bind "$BIND"
