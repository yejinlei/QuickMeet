#!/usr/bin/env bash
# 场景七：录制 + AI 纪要
# ai.base_url 必须本地/内网，公网会报错。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIND="${BIND:-192.168.0.10}"
AI_URL="${AI_URL:-http://127.0.0.1:3000/v1}"
echo "== 场景七：录制 + AI 纪要 | bind=$BIND ai=$AI_URL =="
echo "会议数据落盘: ./data/meetings"
cd "$ROOT"
export QM_NETWORK_BIND_HOST="$BIND"
export QM_AUTH_TLS_ENABLED="${QM_AUTH_TLS_ENABLED:-true}"
export QM_AI_ENABLED="true"
export QM_AI_BASE_URL="$AI_URL"
export QM_AI_TIMEOUT_MS="${QM_AI_TIMEOUT_MS:-30000}"
export QM_STORAGE_DATA_DIR="${QM_STORAGE_DATA_DIR:-./data/meetings}"
cargo build -p qm-demo --features webrtc --release
exec ./target/release/qm-demo --signal --bind "$BIND"
