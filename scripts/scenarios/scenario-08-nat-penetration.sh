#!/usr/bin/env bash
# 场景八：外网穿透接入（STUN/TURN/QuickRelay）
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
PUBLIC_IP="${PUBLIC_IP:-120.48.95.95}"
STUN="${STUN:-stun:192.168.0.100:3478}"
TURN="${TURN:-turn:192.168.0.100:3478?transport=udp}"
echo "== 场景八：外网穿透接入 | public=$PUBLIC_IP stun=$STUN =="
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_AUTH_TLS_ENABLED="${QM_AUTH_TLS_ENABLED:-true}"
export QM_PUBLIC_IP="$PUBLIC_IP"
export QM_UDP_PORT_MIN="${QM_UDP_PORT_MIN:-50000}"
export QM_UDP_PORT_MAX="${QM_UDP_PORT_MAX:-50100}"
export QM_ICE_STUN_URLS="[\"$STUN\"]"
export QM_ICE_TURN_URLS="[\"$TURN\"]"
export QM_ICE_TURN_USERNAME="${QM_ICE_TURN_USERNAME:-quickmeet}"
export QM_ICE_TURN_CREDENTIAL="${QM_ICE_TURN_CREDENTIAL:-turn-secret}"
export QM_ICE_FORCE_RELAY="${QM_ICE_FORCE_RELAY:-false}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --signal --bind "$BIND"
