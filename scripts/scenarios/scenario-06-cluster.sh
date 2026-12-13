#!/usr/bin/env bash
# 场景六：集群横向扩展（NATS）
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
NODE_ID="${NODE_ID:-node-1}"
NATS_SERVER="${NATS_SERVER:-127.0.0.1}"
ADVERTISED="${ADVERTISED:-${BIND}:8080}"
echo "== 场景六：集群横向扩展 | node=$NODE_ID nats=${NATS_SERVER}:4222 advertised=$ADVERTISED =="
command -v nats-server >/dev/null || echo "提示: 先启动 NATS（nats-server -p 4222 或 docker run -p 4222:4222 nats:2.10.21-alpine）" >&2
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_CLUSTER_SERVER="$NATS_SERVER"
export QM_CLUSTER_PORT="${QM_CLUSTER_PORT:-4222}"
export QM_CLUSTER_CLUSTER_ID="${QM_CLUSTER_CLUSTER_ID:-quickmeet}"
export QM_CLUSTER_NODE_ID="$NODE_ID"
export QM_CLUSTER_ADVERTISED_ADDR="$ADVERTISED"
export QM_CLUSTER_NODE_ROLE="${QM_CLUSTER_NODE_ROLE:-full}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --cluster --bind "$BIND"
