# QuickMeet 用户手册

> 版本：v2.0（全面重写） · 适用代码：`F:\src\QuickMeet` 当前主干
> 配套：本手册是**使用视角**权威说明，覆盖①快速上手、②全部配置项与示例、③各类应用场景、④部署与验证，全部配 Mermaid 图示。架构/WebRTC 原理见 [架构手册](ARCHITECTURE.md)。

---

## 目录

- [1. 快速上手（5 分钟跑起来）](#1-快速上手)
- [2. 配置总览（全部配置项）](#2-配置总览)
- [3. 配置示例大全（含完整 TOML）](#3-配置示例大全)
- [4. 网络与穿透（STUN/TURN/QuickRelay）](#4-网络与穿透)
- [5. 应用场景与操作指南](#5-应用场景与操作指南)
- [6. 部署与运维（含集群/容器/Caddy）](#6-部署与运维)
- [7. 客户端接入指南](#7-客户端接入指南)
- [8. 排错速查表](#8-排错速查表)
- [9. 附录：环境变量速查 / 端口速查](#9-附录)

---

## 1. 快速上手

### 1.1 环境要求

| 项 | 要求 |
|---|---|
| Rust | **1.75+**（`rustup toolchain list` 检查） |
| C 工具链 | 仅当启用 `webrtc` feature（MSVC 编译器；MinGW 缺 `cl.exe` 无法编译 webrtc→ring） |
| ffmpeg | 仅 MCU 混流（`--mcu`）需要，`ffmpeg` 在 PATH |
| 网络 | 内网 `192.168.0.0/24`（默认 `[network] cidrs`） |

### 1.2 三种运行方式

```mermaid
flowchart TB
    A[源码: F:\\src\\QuickMeet] --> B{cargo 构建}
    B -->|"方式A: cargo build --release"| C[./target/release/qm-demo<br/>秒级 codec 报告]
    B -->|"方式B: cargo test --workspace"| D[全量回归 260+ 测试]
    B -->|"方式C: cargo build --features webrtc"| E[./target/debug/qm-demo<br/>--interop 互通验证]
```

**方式 A — 快速 codec 报告**（默认，无 webrtc）：

```bash
cd F:\src\QuickMeet
cargo build --release
./target/release/qm-demo --frames 20 --json-report
# → 原子写入 {storage.data_dir}/codec-report.json
```

**方式 B — 全量回归**：

```bash
cargo test --workspace
```

**方式 C — webrtc 互通验证**（需 MSVC）：

```bash
cargo build -p qm-demo --features webrtc
./target/debug/qm-demo --bind 127.0.0.1 --interop --room vp8 --stream camera --duration 90
```

### 1.3 信令模式长跑

```bash
QM_NETWORK_BIND_HOST=127.0.0.1 ./target/release/qm-demo --signal --bind 127.0.0.1
# Ctrl+C 退出；探活: curl http://127.0.0.1:18191/healthz
```

> 注意：`--signal` 模式默认拒绝启动信令，除非 `auth.tls.enabled=true` 或显式 `--no-tls`。默认端口：媒体 8080、信令 HTTP 8081、ICE 网关 8083（=8081+2）。

---

## 2. 配置总览

### 2.1 加载顺序

```mermaid
flowchart LR
    A[config/default.toml] --> M[合并]
    B[config/local.json<br/>存在才加载] --> M
    C[环境变量 QM_*] --> M
    M --> OUT[最终配置 AppConfig]
```

**优先级**：代码默认值 < `config/default.toml` < `config/local.json`（现场覆盖）< 环境变量 `QM_*`。

> ⚠️ **前缀是 `QM_`**（不是 `QUICKMEET_`）；**只按第一个 `_` 分层**：`QM_MEDIA_SIGNALING_PORT` → `media.signaling_port`。写错字段名直接报错。Vec 字段只能用 JSON 数组（`QM_NETWORK_CIDRS_0` 会被拒绝）。

### 2.2 全部配置段（`AppConfig`）

共 **9 段**，字段与默认值：

#### `[media]` — 媒体服务

| 字段 | 默认 | 说明 |
|---|---|---|
| `port` | `8080` | 媒体 UDP 端口 |
| `signaling_port` | `8081` | 信令 HTTP 端口 |
| `max_participants` | `64` | 每房间人数上限（0=不限） |
| `idle_timeout_secs` | `600` | 空闲超时（秒） |

#### `[network]` — 内网约束

| 字段 | 默认 | 说明 |
|---|---|---|
| `cidrs` | `["192.168.0.0/24"]` | 允许的客户端网段白名单 |
| `bind_host` | `"192.168.0.10"` | 绑定地址（`--bind` 优先） |

#### `[logging]` — 日志

| 字段 | 默认 | 说明 |
|---|---|---|
| `level` | `"info"` | 日志级别 |
| `file_dir` | `""` | 日志目录（空=不写文件） |
| `json` | `false` | JSON 格式日志 |

#### `[storage]` — 存储

| 字段 | 默认 | 说明 |
|---|---|---|
| `data_dir` | `"./data/meetings"` | 会议数据目录 |
| `encrypted` | `false` | 存储加密 |

#### `[ai]` — AI 能力

| 字段 | 默认 | 说明 |
|---|---|---|
| `enabled` | `false` | AI 开关（默认关） |
| `base_url` | `"http://127.0.0.1:3000/v1"` | **必须本地/内网**，公网报错 |
| `timeout_ms` | `30000` | 超时 |

#### `[cluster]` — NATS 集群

| 字段 | 默认 | 说明 |
|---|---|---|
| `server` | `"127.0.0.1"` | NATS 服务器地址 |
| `port` | `4222` | NATS 端口 |
| `cluster_id` | `"quickmeet"` | 集群 ID |
| `node_id` | `"node-1"` | 本节点 ID |
| `advertised_addr` | `"192.168.0.10:8080"` | 对外通告地址 |
| `node_role` | `"full"` | `full`/`listener` |
| `heartbeat_secs` | `5` | 心跳间隔 |
| `unhealthy_misses` | `2` | 判死阈值（判死窗口 10s） |
| `failover_target_secs` | `10` | 故障迁移目标 |
| `join_target_secs` | `30` | 加入目标 |
| `request_timeout_secs` | `3` | 请求超时（须 < 心跳） |
| `max_rooms_per_node` | `64` | 单节点房间上限 |
| `listener_capacity` | `20000` | 旁听节点容量 |
| `listener_fanout` | `200` | 旁听分发扇出 |

#### `[auth]` — 鉴权与 TLS

| 字段 | 默认 | 说明 |
|---|---|---|
| `enabled` | `false` | JWT 鉴权开关 |
| `jwt_secret` | `""` | **≥32 字节**，空且 enabled→拒绝启动 |
| `jwt_algorithm` | `"HS256"` | 仅 HS256（其他拒绝） |
| `jwt_exp_secs` | `86400` | Token 有效期 |
| `jwt_clock_skew_secs` | `60` | 时钟偏移容忍 |
| `jwt_verify_exp` | `true` | 校验过期 |
| `jwt_issuer` | `""` | 期望 issuer |
| `jwt_audience` | `""` | 期望 audience |
| `jwt_required_domain` | `""` | 域名白名单 |
| `tls.enabled` | `false` | **false 时拒绝启动信令** |
| `tls.cert_file` | `""` | 证书路径 |
| `tls.key_file` | `""` | 私钥路径 |
| `tls.cert_pem` | `""` | 内联证书 |
| `tls.key_pem` | `""` | 内联私钥 |
| `tls.self_signed_cn` | `"QuickMeet Signaling"` | 自签 CN |
| `tls.self_signed_days` | `90` | 自签有效期 |
| `tls.min_tls_version` | `"1.2"` | 仅 1.2/1.3 |

> 证书优先级：`cert_file` > `cert_pem` > 自动自签。

#### `[room]` — 房间行为

| 字段 | 默认 | 说明 |
|---|---|---|
| `grace_secs` | `300` | 空房回收宽限 |
| `max_events` | `256` | 事件上限 |
| `default_max_participants` | `64` | 默认人数上限 |
| `default_waiting_room` | `false` | 默认等候室 |
| `approval_timeout_secs` | `60` | 审批超时 |
| `appt_reminder_mins` | `15` | 预约提醒 |
| `appt_auto_create_lead_secs` | `60` | 预约自动创建提前量 |
| `notify_in_app/desktop/mobile` | `true` | 各端通知 |

#### `[ice]` — 穿透

| 字段 | 默认 | 说明 |
|---|---|---|
| `stun_urls` | `[]` | STUN 服务器列表 |
| `turn_urls` | `[]` | TURN 服务器列表 |
| `turn_username` | `""` | TURN 用户名 |
| `turn_credential` | `""` | TURN 凭证 |
| `force_relay` | `false` | 强制 TURN 中转 |

### 2.3 运行期专用 env（不进配置对象）

`QM_PUBLIC_IP`、`QM_UDP_PORT_MIN`、`QM_UDP_PORT_MAX`、`QM_WEBRTC_DEBUG`、`QM_ICE_*`、`QM_FFMPEG`。

---

## 3. 配置示例大全

### 3.1 完整 `config/default.toml`

> 位于 `config/default.toml`（126 行）。以下为关键片段（字段与默认值一致，含 Global 约束注释）：

```toml
# ===== 全局约束（Global constraints）=====
# - 媒体端口固定 8080（内网私有化）
# - 仅内网网段允许接入（192.168.0.0/24）
# - AI 仅本地/内网（公网拒绝）
# - 数据仅本地存储（./data/meetings）

[media]
port = 8080
signaling_port = 8081
max_participants = 64
idle_timeout_secs = 600

[network]
cidrs = ["192.168.0.0/24"]
bind_host = "192.168.0.10"

[logging]
level = "info"
file_dir = ""
json = false

[storage]
data_dir = "./data/meetings"
encrypted = false

[ai]
enabled = false
base_url = "http://127.0.0.1:3000/v1"
timeout_ms = 30000

[cluster]
server = "127.0.0.1"
port = 4222
cluster_id = "quickmeet"
node_id = "node-1"
advertised_addr = "192.168.0.10:8080"
node_role = "full"
heartbeat_secs = 5
unhealthy_misses = 2
failover_target_secs = 10
join_target_secs = 30
request_timeout_secs = 3
max_rooms_per_node = 64
listener_capacity = 20000
listener_fanout = 200

[auth]
enabled = false
jwt_secret = ""
jwt_algorithm = "HS256"
jwt_exp_secs = 86400
jwt_clock_skew_secs = 60
jwt_verify_exp = true
jwt_issuer = ""
jwt_audience = ""
jwt_required_domain = ""

[auth.tls]
enabled = false
cert_file = ""
key_file = ""
cert_pem = ""
key_pem = ""
self_signed_cn = "QuickMeet Signaling"
self_signed_days = 90
bind_host = ""
min_tls_version = "1.2"

[room]
grace_secs = 300
max_events = 256
default_max_participants = 64
default_waiting_room = false
approval_timeout_secs = 60
appt_reminder_mins = 15
appt_auto_create_lead_secs = 60
notify_in_app = true
notify_desktop = true
notify_mobile = true

[ice]
stun_urls = []
turn_urls = []
turn_username = ""
turn_credential = ""
force_relay = false
```

### 3.2 环境变量版（`config/container.env`）

用于 docker-compose `env_file`。关键差异：`QM_CLUSTER_SERVER=qm-nats`（用容器名而非 127.0.0.1）、`QM_NETWORK_BIND_HOST=0.0.0.0`、`RUST_LOG=info,webrtc=debug,qm_media=trace`：

```dotenv
QM_MEDIA_PORT=8080
QM_MEDIA_SIGNALING_PORT=8081
QM_MEDIA_MAX_PARTICIPANTS=64
QM_NETWORK_BIND_HOST=0.0.0.0
QM_NETWORK_CIDRS=["192.168.0.0/24"]
QM_CLUSTER_SERVER=qm-nats
QM_CLUSTER_PORT=4222
QM_CLUSTER_CLUSTER_ID=quickmeet
QM_CLUSTER_NODE_ID=node-1
RUST_LOG=info,webrtc=debug,qm_media=trace
```

### 3.3 私有化现场覆盖（`config/local.json.example`）

> 同结构 JSON 覆盖，无 `[room]` 段。示例（42 行）：

```json
{
  "media": { "port": 8080, "signaling_port": 8081, "max_participants": 32 },
  "network": { "cidrs": ["10.0.0.0/8"], "bind_host": "10.0.0.5" },
  "auth": {
    "enabled": true,
    "jwt_secret": "your-32+-char-secret-key-here-0000",
    "jwt_issuer": "quickmeet",
    "jwt_audience": "internal"
  },
  "ice": {
    "stun_urls": ["stun:10.0.0.100:3478"],
    "turn_urls": ["turn:10.0.0.100:3478"],
    "turn_username": "quickmeet",
    "turn_credential": "turn-secret"
  }
}
```

### 3.4 启用 JWT + WSS（生产推荐）

```toml
[auth]
enabled = true
jwt_secret = "please-change-me-32-byte-minimum-secret!!"
jwt_algorithm = "HS256"
jwt_issuer = "quickmeet"
jwt_audience = "internal"
jwt_required_domain = "example.com"

[auth.tls]
enabled = true
cert_file = "/etc/quickmeet/cert.pem"
key_file = "/etc/quickmeet/key.pem"
min_tls_version = "1.3"
```

> 未配置证书时自动生成自签（`self_signed_cn`，90 天）。

### 3.5 配置字段 → 环境变量对照示例

| 配置字段 | 环境变量 |
|---|---|
| `media.port` | `QM_MEDIA_PORT` |
| `media.signaling_port` | `QM_MEDIA_SIGNALING_PORT` |
| `network.bind_host` | `QM_NETWORK_BIND_HOST` |
| `network.cidrs` | `QM_NETWORK_CIDRS`（JSON 数组） |
| `cluster.server` | `QM_CLUSTER_SERVER` |
| `auth.enabled` | `QM_AUTH_ENABLED` |
| `auth.jwt_secret` | `QM_AUTH_JWT_SECRET` |
| `ai.enabled` | `QM_AI_ENABLED` |

---

## 4. 网络与穿透

### 4.1 私有化默认（内网直连）

默认 `[ice] stun_urls=[]`，**只留 host candidate**（`peer_connection.rs` 注释）。适用于同网段内网客户端：

```mermaid
flowchart LR
    A[客户端 192.168.0.x] -->|"host candidate 直连"| Q[QuickMeet 192.168.0.10:8080]
```

### 4.2 跨 NAT 接入（STUN/TURN/QuickRelay）

配置 `[ice]` 段注入 STUN/TURN：

```toml
[ice]
stun_urls = ["stun:10.0.0.100:3478"]
turn_urls = ["turn:10.0.0.100:3478"]
turn_username = "quickmeet"
turn_credential = "turn-secret"
force_relay = false
```

```mermaid
flowchart LR
    A[外网客户端<br/>NAT 后] -->|"srflx: STUN 发现映射"| STUN[STUN 10.0.0.100]
    A -->|"relay 兜底"| TURN[TURN 10.0.0.100]
    STUN -->|"候选交换"| Q[QuickMeet]
    TURN -->|"中转"| Q
```

> 对接 QuickRelay 时通过 `[ice]` 配置 + 动态签发 Ephemeral TURN 凭证；QuickRelay STUN 建连实测 0.44s。

### 4.3 强制中继

```toml
[ice]
force_relay = true
# 客户端只用 relay 候选，适用于严格防火墙/全锥形 NAT 不可达场景
```

---

## 5. 应用场景与操作指南

### 5.1 场景总览

```mermaid
flowchart TB
    S1[1:1 点对点互通] --> Q[QuickMeet]
    S2[多人会议 SFU 转发] --> Q
    S3[多人会议 MCU 混流] --> Q
    S4[屏幕共享/白板/投票] --> Q
    S5[SIP 电话互通] --> Q
    S6[集群横向扩展] --> Q
    S7[录制 + AI 纪要] --> Q
    S8[外网穿透接入] --> Q
    S9[E2EE 加密会议] --> Q
```

### 5.2 场景一：1:1 点对点互通验证（`--interop`）

**用途**：验证 webrtc-rs 与浏览器互通、ICE/DTLS 建连。

```bash
# --features webrtc 必加：否则 --interop/--room/--stream/--mcu 等参数在编译期不存在
cargo build -p qm-demo --features webrtc
./target/debug/qm-demo --bind 127.0.0.1 --interop --room vp8 --stream camera --duration 90
# --bind        绑定地址；--interop 进入互操作网关会话（信令+ICE 双向连通）
# --room        房间名，仅区分会话；--stream camera 走 VP8 / screen 走 H.264
# --duration 90 自动持续秒数，到期自退出；不加则默认 300s
# 打开 http://127.0.0.1:8083/ 本地验证页（网关端口 = 媒体端口 8080 + 3）
```

| 参数 | 说明 |
|---|---|
| `--room vp8` | 房间名（`camera`=VP8 目标 / `screen`=H.264 目标） |
| `--stream camera` | 流类型（camera=VP8 / screen=H.264） |
| `--h264` | 强制 H.264 |
| `--duration 90` | 时长（秒） |

**浏览器探针**（`pw_probe.js`）：

```bash
NODE_PATH="$(npm root -g)" QM_ROOM=vp8 QM_STREAM=camera QM_DUR=25 node pw_probe.js
```

### 5.3 场景二：多人会议（SFU 默认）

```bash
cargo build --release --features webrtc
./target/release/qm-demo --signal --bind 192.168.0.10
# --signal   信令模式（HTTP/WS + ICE 网关）；不加 --mcu 即默认 SFU 转发主路径
# --bind     绑定地址，可省略以用 [network] bind_host；客户端需在本机 network.cidrs 网段内
# 注意：信令模式默认拒绝启动，除非 [auth.tls] enabled=true 或显式加 --no-tls（本地联调用）
# 打开 http://192.168.0.10:8083/meet 完整会议室（ICE 网关端口 = 信令端口 8081 + 2）
```

**特性**：Simulcast 三层（360p/720p/1080p）自适应、无人订阅自动停推（Dynacast）、NACK/FEC 弱网恢复、GCC 带宽估计。

### 5.4 场景三：多人会议（MCU 混流，`--mcu`）

**用途**：服务端把 N 路输入合成单路输出，客户端只收一条视频轨（省上行带宽、统一画面）。

```bash
# MCU 混流需 ffmpeg 在 PATH 中（可被 QM_FFMPEG 覆盖）
# --features webrtc 必加：否则 --mcu 参数在编译期不存在
cargo build --release --features webrtc
./target/release/qm-demo --signal --mcu --bind 192.168.0.10
# 注意：--mcu 仅在 --interop 模式会话中生效；MCU 模式下视频包不再透传，
#       各参与者 VP8 RTP 经 UDP:16000/16002… 喂给 ffmpeg，引擎输出的单路合成流(16500)
#       才是浏览器收到的唯一视频轨；若 out_frames 不增长，见 §8 排错"MCU 不产帧"。
```

> `--mcu` 仅在 `--interop` 生效时启用（见 `main.rs` feature 门控）；MCU 模式下视频包**不再透传**，只喂给 ffmpeg，引擎输出的单路合成流是浏览器收到的唯一视频轨。

**布局**（`McuLayout`）：`SideBySide`（2 路）、`Grid2x2`（4 路）、`Grid3x3`（9 路）、`SpeakerSpotlight`（4 路+演讲者）。

```mermaid
flowchart LR
    A["参与者 A<br/>VP8 RTP"] -->|"UDP:16000"| FF[ffmpeg xstack 合成]
    B["参与者 B<br/>VP8 RTP"] -->|"UDP:16002"| FF
    C["参与者 C"] -->|"UDP:16004"| FF
    FF -->|"单路合成<br/>UDP:16500"| OUT[浏览器收到唯一视频轨]
```

**调用时序**：

```mermaid
sequenceDiagram
    autonumber
    participant A as 参与者 A
    participant B as 参与者 B
    participant H as Hub(with_mcu)
    participant E as McuEngine
    participant F as ffmpeg 混流进程
    participant Sub as 订阅者
    A->>H: 上报 VP8 帧(payload_cb)
    B->>H: 上报 VP8 帧
    H->>E: feed_video slot0
    H->>E: feed_video slot1
    E->>E: ensure_engine() 按 active_slot_signature 拉起/重建
    E->>F: 写 UDP:16000 / 16002(探测期关键帧闸门)
    F->>F: 解码→xstack 合成→libvpx 重编码
    F->>E: UDP:16500 单路合成 RTP
    E->>Sub: write_rtp 广播唯一合成视频轨
    Note over E,F: 若 out_frames 未增长 → 每 2s 发 PLI 请求关键帧
```

**验证**：`McuEngine::output_frames()` 运行时计数；e2e 测试打印 `"MCU 闭环：合成输出 {} 帧（引擎计数 {}），slot0 已喂 {} 包"`。

### 5.5 场景四：屏幕共享 / 白板 / 投票

- **屏幕共享**：`screen-share` 信令 + H.264 流（`--stream screen`）。
- **白板**：`whiteboard` 信令（`WhiteboardOp`: draw/erase/clear/undo）。
- **投票/举手/表情**：`web/room/index.html` 内置 UI + `collab` 信令。

### 5.6 场景五：SIP 电话互通（预留）

`qm-signaling::sip_bridge`：`sip-dial`/`sip-hangup` 信令 → `SipCall` 状态机（dialing/ringing/active/terminated）。当前为信令层预留，无生产呼叫路径。

### 5.7 场景六：集群横向扩展（NATS）

```bash
# 每节点
./target/release/qm-demo --cluster --bind 192.168.0.10
```

```mermaid
flowchart LR
    N1[node-1 8080/8081] <-->|"hb 5s"| B[NATS qm-nats:4222]
    N2[node-2 8082/18081] <-->|"hb 5s"| B
    N3[listener-1] <-->|"hb 5s"| B
```

**判死/迁移**：心跳 5s × 判死 2 次 = 10s 窗口 → 故障迁移 10s → 加入 30s。

### 5.8 场景七：录制 + AI 纪要

```toml
[ai]
enabled = true
base_url = "http://127.0.0.1:3000/v1"  # 必须本地/内网
timeout_ms = 30000
```

`EgressJob{ffmpeg_args, ai_base_url}` 启动录制任务；公网 `base_url` 会报错 `"ai_base_url must point to a local or private LAN SiliconFlow endpoint"`（私有化硬约束）。

### 5.9 场景八：外网穿透接入

见 §4.2（STUN/TURN/QuickRelay）。配合 `QM_PUBLIC_IP`、`QM_UDP_PORT_MIN/MAX`、`QM_ICE_*`。

### 5.10 场景九：E2EE 加密会议

SDK 侧开关（`web/sdk/quickmeet-sdk.js`）；`qm-sfu::e2ee` 密文透传，`Ratchet` 密钥链。

### 5.11 房间权限与等候室

```toml
[room]
default_max_participants = 64
default_waiting_room = true   # 默认启用等候室
approval_timeout_secs = 60
grace_secs = 300               # 空房 5 分钟回收
```

---

## 6. 部署与运维

### 6.1 本地构建部署

```bash
cargo build --release --features webrtc
./target/release/qm-demo --signal --bind 192.168.0.10
```

### 6.2 集群 Docker Compose（3 节点）

见 `docs/CLUSTER_DESIGN.md`。关键：容器内 `QM_CLUSTER_SERVER=qm-nats`（容器名），`QM_NETWORK_BIND_HOST=0.0.0.0`；日志 `/opt/quickmeet/logs`，数据 `/opt/quickmeet/data/meetings`（named volume）。

### 6.3 Caddy HTTPS 网关（RUNBOOK §6）

完整 Caddyfile（见 `docs/RUNBOOK.md`）：

```caddy
quickmeet.example.com {
    reverse_proxy 192.168.0.10:8081
}
```

### 6.4 自签证书（开发）

```bash
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout key.pem -out cert.pem -days 90 \
  -subj "/CN=QuickMeet Signaling"
```

### 6.5 验证清单

| 命令 | 验证 |
|---|---|
| `curl http://127.0.0.1:18191/healthz` | 信令探活 |
| `cargo test --workspace` | 全量回归 |
| `cargo test -p qm-media --features webrtc -- --ignored -- --nocapture` | MCU e2e |
| 浏览器 `http://<ip>:8083/` | 互通验证页 |

---

## 7. 客户端接入指南

### 7.1 客户端矩阵

| 端 | 路径 | 说明 |
|---|---|---|
| Web | `web/room/index.html` + `web/sdk/quickmeet-sdk.js` | 完整会议室 + SDK（自动 ICE Restart） |
| Tauri 桌面 | `clients/desktop-tauri/src-tauri/src/main.rs` | 加载内嵌 `web/room/index.html` |
| Flutter 移动 | `clients/` 矩阵 | 跨平台移动端 |
| Android | `clients/` 矩阵 | Kotlin |
| iOS | `clients/` 矩阵 | Swift |
| Rust CLI | `demos/qm-demo` | `--interop` 验证器 |

### 7.2 Web 接入流程

```mermaid
sequenceDiagram
    participant U as 用户
    participant S as SDK quickmeet-sdk.js
    participant R as 会议室 RTCPeerConnection
    U->>S: join(room, token)
    S->>R: new RTCPeerConnection(iceServers)
    R->>S: offer/answer SDP
    S->>R: ICE 候选交换
    R->>R: 媒体收发
```

---

## 8. 排错速查表

| 症状 | 原因 | 处理 |
|---|---|---|
| `qm-demo --signal` 拒绝启动 | `auth.tls.enabled=false` | 加 `--no-tls` 或配置 `[auth.tls]` |
| 信令启动即报"jwt_secret 空" | `auth.enabled=true` 且密钥空/短 | 设置 ≥32 字节 `QM_AUTH_JWT_SECRET` |
| 浏览器连不上媒体 | 网段不在 `network.cidrs` | 改 `QM_NETWORK_CIDRS=["192.168.0.0/24"]` |
| MCU 不产帧（0 帧） | ffmpeg 探测期未收关键帧 | 确认 `vp8_is_keyframe` 闸门；观察 `out_frames` 报表 |
| MCU 合成尺寸报错 | `Could not find codec parameters` | 关键帧闸门未生效（探测期第一个包非关键帧） |
| webrtc 编译失败 | MinGW 缺 MSVC `cl.exe` | 用 MSVC 机器 |
| `ai_base_url` 报错 | 配置了公网 AI 地址 | 改为本地/内网地址 |
| 外网连不通 | 未配 STUN/TURN | 配置 `[ice]` 段 + QuickRelay |

---

## 9. 附录

### 9.1 环境变量速查

| 变量 | 对应配置 | 说明 |
|---|---|---|
| `QM_MEDIA_PORT` | `media.port` | 媒体端口 |
| `QM_MEDIA_SIGNALING_PORT` | `media.signaling_port` | 信令端口 |
| `QM_NETWORK_BIND_HOST` | `network.bind_host` | 绑定地址 |
| `QM_NETWORK_CIDRS` | `network.cidrs` | 网段白名单（JSON） |
| `QM_CLUSTER_SERVER` | `cluster.server` | NATS 地址 |
| `QM_AUTH_ENABLED` | `auth.enabled` | JWT 开关 |
| `QM_AUTH_JWT_SECRET` | `auth.jwt_secret` | JWT 密钥（≥32B） |
| `QM_AI_ENABLED` | `ai.enabled` | AI 开关 |
| `QM_PUBLIC_IP` | 运行期 | 公网 IP |
| `QM_FFMPEG` | 运行期 | ffmpeg 路径 |

### 9.2 端口速查

| 服务 | 默认端口 |
|---|---|
| 媒体 UDP | 8080 |
| 信令 HTTP | 8081 |
| ICE 网关 / 验证页 | 8083（=`signaling_port+2`） |
| interop 网关 | 8083（=`media_port+3`） |
| MCU 输入 | `16000 + i*2` |
| MCU 输出 | 16500 |
| NATS | 4222 |

---

*本文档由 QuickMeet 产品团队维护。配置变更须同步更新架构手册与本文档。*
