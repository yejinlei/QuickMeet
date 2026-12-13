# QuickMeet 应用场景配置与脚本

本目录提供**用户手册第 5 章 9 大应用场景**的开箱即用配置示例与启动脚本，与 `docs/user-manual.html`（用户手册）第 5 章一一对应。

## 快速开始

```powershell
# 列出 9 大场景与启动方式
powershell -ExecutionPolicy Bypass -File scripts\scenarios\run-all.ps1

# 运行场景一（1:1 点对点互通验证）
powershell -ExecutionPolicy Bypass -File scripts\scenarios\run-all.ps1 -Scenario 1
```

也可以直接运行单个场景脚本：`scripts\scenarios\scenario-0X-*.ps1`。

## 目录结构

```
scripts/scenarios/
├── run-all.ps1                  # 一键运行器（列出 / 单场景运行）
├── common.ps1                   # 公共库：构建、定位二进制、设置 QM_* 环境变量、检查外部命令
├── scenario-01-p2p-interop.ps1  # 场景一：1:1 点对点互通验证
├── scenario-02-sfu-meeting.ps1  # 场景二：多人会议 SFU 转发
├── scenario-03-mcu-mix.ps1      # 场景三：多人会议 MCU 混流
├── scenario-04-collab.ps1       # 场景四：屏幕共享/白板/投票
├── scenario-05-sip-bridge.ps1   # 场景五：SIP 电话互通（预留）
├── scenario-06-cluster.ps1      # 场景六：集群横向扩展（NATS）
├── scenario-07-record-ai.ps1    # 场景七：录制 + AI 纪要
├── scenario-08-nat-penetration.ps1  # 场景八：外网穿透接入（STUN/TURN/QuickRelay）
├── scenario-09-e2ee.ps1         # 场景九：E2EE 加密会议
└── config/
    ├── scenario-01.toml … scenario-09.toml   # 每场景一份裁剪配置示例（含注释）
```

## 9 大场景一览

| No. | 场景 | 脚本 | 关键点 |
|---|---|---|---|
| 1 | 1:1 点对点互通验证 | `scenario-01-p2p-interop.ps1` | `--interop`，`--features webrtc`，网关端口 = 媒体端口 + 3 |
| 2 | 多人会议 SFU 转发 | `scenario-02-sfu-meeting.ps1` | `--signal`，Simulcast/Dynacast/NACK/GCC，WSS 强制（`[auth.tls]`） |
| 3 | 多人会议 MCU 混流 | `scenario-03-mcu-mix.ps1` | `--mcu`，ffmpeg 必装，输入 UDP 16000+i*2、输出 16500 |
| 4 | 屏幕共享/白板/投票 | `scenario-04-collab.ps1` | screen-share + H.264 / whiteboard / collab 信令 |
| 5 | SIP 电话互通（预留） | `scenario-05-sip-bridge.ps1` | `sip_bridge` 信令层预留，无生产呼叫路径 |
| 6 | 集群横向扩展 | `scenario-06-cluster.ps1` | `--cluster`，NATS 协调点，判死窗口 10s，迁移 10s |
| 7 | 录制 + AI 纪要 | `scenario-07-record-ai.ps1` | `ai.base_url` 必须本地/内网，EgressJob 落盘 `./data/meetings` |
| 8 | 外网穿透接入 | `scenario-08-nat-penetration.ps1` | `[ice]` STUN/TURN + `QM_PUBLIC_IP` / `QM_UDP_PORT_*` |
| 9 | E2EE 加密会议 | `scenario-09-e2ee.ps1` | SDK 侧开关 + `qm-sfu::e2ee` 密文透传，Ratchet 密钥链 |

## 配置加载原则（重要）

- 优先级：**代码默认 < `config/default.toml` < `config/local.json` < 环境变量 `QM_*`**。
- 脚本一律用 `QM_*` 环境变量覆盖，**无需修改任何配置文件**即可运行。
- 前缀是 **`QM_`**（不是 `QUICKMEET_`）；只按第一个 `_` 分层：`QM_MEDIA_SIGNALING_PORT` → `media.signaling_port`。
- Vec 字段只能 JSON 数组：`QM_NETWORK_CIDRS=["192.168.0.0/24"]`。

## 已知注意点

- **没有 `--no-tls` CLI 开关**（手册旧文，代码无此参数）。信令模式走 WSS 强制约束，本地联调用 `QM_AUTH_TLS_ENABLED=true` 自动自签证书。
- `--mcu` **只在 `--interop` 模式下生效**，且需 `--features webrtc` + ffmpeg。
- `--cluster` 需先启动 NATS（`nats-server -p 4222` 或 `docker run -p 4222:4222 nats:2.10.21-alpine`）。
- 绑定地址默认 `192.168.0.10`；本机没有该网卡时改用 `127.0.0.1`（`QM_NETWORK_BIND_HOST`）。
