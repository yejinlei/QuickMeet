#!/usr/bin/env bash
# ============================================================================
# QuickMeet 应用场景一键运行器（Linux/macOS）
# 用法: ./run-all.sh [场景号 1..9]
#   不带参数: 列出 9 大场景
#   例: ./run-all.sh 3   -> MCU 混流
# 等价 PowerShell 入口：scripts\scenarios\run-all.ps1
# ============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

SCEN="${1:-}"

if [ -z "$SCEN" ]; then
    echo "QuickMeet 应用场景一键运行器"
    echo "用法: ./run-all.sh [场景号 1..9]"
    echo
    echo "  1 = 1:1 点对点互通验证"
    echo "  2 = 多人会议 SFU 转发"
    echo "  3 = 多人会议 MCU 混流"
    echo "  4 = 屏幕共享/白板/投票"
    echo "  5 = SIP 电话互通（预留）"
    echo "  6 = 集群横向扩展"
    echo "  7 = 录制 + AI 纪要"
    echo "  8 = 外网穿透接入"
    echo "  9 = E2EE 加密会议"
    echo
    echo "例: ./run-all.sh 3"
    exit 0
fi

case "$SCEN" in
    1) SCRIPT="scenario-01-p2p-interop" ;;
    2) SCRIPT="scenario-02-sfu-meeting" ;;
    3) SCRIPT="scenario-03-mcu-mix" ;;
    4) SCRIPT="scenario-04-collab" ;;
    5) SCRIPT="scenario-05-sip-bridge" ;;
    6) SCRIPT="scenario-06-cluster" ;;
    7) SCRIPT="scenario-07-record-ai" ;;
    8) SCRIPT="scenario-08-nat-penetration" ;;
    9) SCRIPT="scenario-09-e2ee" ;;
    *)
        echo "无效场景号: $SCEN（应为 1-9）" >&2
        exit 1
        ;;
esac

echo "== 运行场景 $SCEN：$SCRIPT =="
cd "$ROOT"
exec bash "scripts/scenarios/${SCRIPT}.sh"
