#!/usr/bin/env bash
# 场景九：E2EE 加密会议
# E2EE 开关在浏览器 SDK；服务端 qm-sfu::e2ee 只透传密文。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
echo "== 场景九：E2EE 加密会议 | bind=$BIND =="
echo "浏览器打开: http://${BIND}:8083/meet"
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_AUTH_TLS_ENABLED="${QM_AUTH_TLS_ENABLED:-true}"
export QM_LOGGING_LEVEL="${QM_LOGGING_LEVEL:-info,qm_sfu=debug}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --signal --bind "$BIND"
