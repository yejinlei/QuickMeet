#!/usr/bin/env bash
# 场景五：SIP 电话互通（预留）
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
echo "== 场景五：SIP 电话互通（预留）| bind=$BIND =="
echo "注意: sip_bridge 为信令层预留，暂无生产呼叫路径。"
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_AUTH_TLS_ENABLED="${QM_AUTH_TLS_ENABLED:-true}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --signal --bind "$BIND"
