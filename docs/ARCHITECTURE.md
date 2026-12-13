# QuickMeet 架构手册

> 版本：v2.0（全面重写） · 适用代码：`F:\src\QuickMeet` 当前主干
> 配套：本文档是**架构视角**权威说明，覆盖①系统架构总览、②WebRTC 原理与实现、③各模块实现细节，全部配 Mermaid 图示。使用视角（应用场景、配置示例、部署）见 [用户手册](USER_GUIDE.md)。

---

## 目录

- [1. 系统定位与设计目标](#1-系统定位与设计目标)
- [2. WebRTC 原理（协议与媒体管线）](#2-webrtc-原理)
- [3. 项目架构总览（Workspace 分层）](#3-项目架构总览)
- [4. 各 Crate 模块实现详解](#4-各-crate-模块实现详解)
- [5. 关键数据流与调用链（时序）](#5-关键数据流与调用链)
- [6. WebRTC 在本项目中的实现方式](#6-webrtc-在本项目中的实现方式)
- [7. 端口 / 配置 / 构建矩阵](#7-端口-配置-构建矩阵)
- [8. 测试与验证体系](#8-测试与验证体系)
- [9. 安全与私有化约束](#9-安全与私有化约束)
- [10. 附录：符号索引与术语表](#10-附录)

---

## 1. 系统定位与设计目标

### 1.1 一句话定位

**QuickMeet** 是一个 **纯 Rust** 构建、基于 **webrtc-rs** 的**私有化、内网优先**的极速视频会议系统：它既是一个 **SFU（选择性转发单元）**，又内置**真实 MCU（混流单元，ffmpeg xstack）**，并附带**集群调度（NATS）、浏览器 Web 会议室、客户端 SDK 与 AI 能力**。

### 1.2 设计目标

| 目标 | 含义 | 体现 |
|---|---|---|
| **私有化** | 全部媒体、信令、数据落地于内网/自有服务器，无第三方媒体流经 | 媒体 UDP + 信令 WS 全本地；AI 仅允许本地/内网 `base_url` |
| **极速** | 端到端媒体延迟毫秒级 | Chrome VP8/H.264 实测 2–9 ms 端到端延迟 |
| **双模式** | SFU 转发 与 MCU 混流 可切换 | `--sfu`（默认）/ `--mcu` 互斥开关 |
| **可横向扩展** | 多节点集群，故障迁移 | `qm-cluster` + NATS 心跳/调度/迁移 |
| **弱网健壮** | NACK / RTX / FEC / GCC 拥塞控制 | `qm-sfu` 的 `bwe`/`recovery` 模块 |
| **安全可控** | JWT 鉴权、WSS/TLS、E2EE、内网网段白名单 | `[auth]`、`[network]` 配置段 |
| **全客户端** | Web / 桌面 / 移动 / CLI | `web/`、`clients/`、SDK |

### 1.3 核心特性矩阵

| 能力 | 状态 | 关键模块 |
|---|---|---|
| 浏览器互通（VP8/H.264/Opus） | ✅ 已验证 | `qm-media` + `browser_node` |
| SFU 选择性转发 | ✅ 主路径 | `qm-sfu` |
| 真实 MCU 混流（xstack 合成） | ✅ 已验证 | `qm-media::mcu_engine` |
| Simulcast / Dynacast | ✅ 设计实现 | `qm-sfu::simulcast` |
| 带宽估计 GCC | ✅ 实现 | `qm-sfu::bwe` |
| 丢包恢复 NACK/FEC | ✅ 实现 | `qm-sfu::recovery` |
| E2EE 端到端加密 | ✅ 实现 | `qm-sfu::e2ee` |
| 集群 / 故障迁移 | ✅ 实现 | `qm-cluster` |
| 房间权限 / 等候室 / 审计 | ✅ 实现 | `qm-signaling::{rooms,auth,audit}` |
| 录制 + 本地 AI 纪要 | ✅ 实现 | `qm-media::egress` + `[ai]` |
| SIP 电话互通 | ⚠️ 信令层预留 | `qm-signaling::sip_bridge` |
| 硬件加速（NVENC/QSV） | ⚠️ 后端探测模型 | `qm-sfu::hwaccel` |

---

## 2. WebRTC 原理

> 本节提炼自参考书《有关 WebRTC》并结合协议事实，用于建立**协议层心智模型**。第 6 节再讲这些原理在 QuickMeet 代码里的**具体落地**。

### 2.1 WebRTC 的整体分层

浏览器/客户端把 WebRTC 抽象为 **Web API → WebRTC C++/Rust API → JSEP（会话描述协议）→ Transport（传输）→ Video/Audio Engine** 的栈：

```mermaid
flowchart TB
    subgraph WebAPI["① Web API（浏览器对象）"]
        GM["getUserMedia()"]
        PC["RTCPeerConnection"]
        DC["RTCDataChannel"]
    end
    subgraph CppAPI["② WebRTC API（原生实现）"]
        JSEP["JSEP / SDP"]
        ICE["ICE Agent + DTLS"]
    end
    subgraph Transport["③ Transport（传输层）"]
        SRTP["SRTP / SRTCP"]
        SCTP["SCTP（数据通道）"]
        UDP["UDP"]
    end
    subgraph Engine["④ 媒体引擎"]
        VC["Video Engine<br/>编码/解码/抖动缓冲"]
        AC["Voice Engine<br/>NetEQ/回声消除/降噪"]
    end
    GM --> VC
    PC --> JSEP
    PC --> ICE
    DC --> SCTP
    JSEP --> SRTP
    ICE --> SRTP
    SCTP --> UDP
    SRTP --> UDP
    VC --> SRTP
    AC --> SRTP
```

**关键点**：信令（SDP/ICE 交换）与媒体（RTP/SRTP 包）是**两条独立通路**。信令走 WebSocket/HTTP，媒体走 UDP。

### 2.2 信令通道：为什么媒体与信令分离

WebRTC 本身**不规定信令协议**，只规定媒体与协商格式。信令负责：交换 `offer/answer`（SDP）、交换 ICE candidate、房间成员管理。

```mermaid
sequenceDiagram
    autonumber
    participant A as 客户端 A
    participant S as 信令服务器(Signaling)
    participant B as 客户端 B
    A->>S: join(room)
    S->>B: peer-joined(A)
    A->>S: offer(SDP)
    S->>B: offer(SDP)
    B->>S: answer(SDP)
    S->>A: answer(SDP)
    A->>S: ice-candidate
    S->>B: ice-candidate
    B->>S: ice-candidate
    S->>A: ice-candidate
    Note over A,B: ICE 收敛后媒体直连(UDP) <br/>信令服务器退出媒体路径
```

QuickMeet 用 WebSocket JSON 报文实现信令（`crates/qm-signaling/src/ws.rs`），报文字段见 §4.2。

### 2.3 连通性：ICE / STUN / TURN

**ICE（Interactive Connectivity Establishment）** 收集候选并做连通性检查：

```mermaid
flowchart LR
    A[客户端 A] -->|"Host候选<br/>192.168.x.x"| NAT1[NAT A]
    A -->|"Srflx候选<br/>STUN 发现公网映射"| STUN1[STUN]
    A -->|"Relay候选<br/>TURN 中转"| TURN1[TURN]
    B[客户端 B] -->|Host| NAT2[NAT B]
    B -->|Srflx| STUN2[STUN]
    B -->|Relay| TURN2[TURN]
    NAT1 <-->|"直连(host-host / srflx)"| NAT2
    TURN1 <-->|"relay 中转兜底"| TURN2
```

- **Host 候选**：网卡本地 IP（内网直连首选）。
- **Srflx（server reflexive）候选**：向 STUN 查询 NAT 后的公网映射。
- **Relay 候选**：TURN 中继，端到端失败时的兜底。

**QuickMeet 私有化约束**：默认 `[ice] stun_urls=[]`，只留 host candidate（见 `peer_connection.rs` 注释"私有化约束：RTCConfiguration.ice_servers 留空，只用 host candidate"）。接入 QuickRelay STUN/TURN 时通过 `[ice]` 配置注入（见用户手册 §4）。

### 2.4 安全：SRTP / SRTCP / DTLS

- **DTLS**：握手协商密钥（在 ICE 之上、SRTP 之下），保证 RTP 媒体加密。
- **SRTP**：加密/认证 RTP 媒体包。
- **SRTCP**：加密/认证 RTCP 控制包（含 NACK、SR/RR、PLI）。

QuickMeet 通过 webrtc-rs 的 `PeerConnectionConfig` 自动建立 DTLS-SRTP（`rtc_configuration_with_ice`），不手写加密。

### 2.5 媒体管线：采集 → 编码 → RTP → 传输 → 解码

```mermaid
flowchart LR
    subgraph Sender["发送端"]
        CAP[采集<br/>camera/mic] --> ENC[编码<br/>VP8/H264/Opus]
        ENC --> PAC[打包 RTP<br/>Depacketize→Packetize]
        PAC --> SEND["SRTP 发送<br/>UDP"]
    end
    subgraph Receiver["接收端"]
        RECV["SRTP 接收<br/>UDP"] --> JB[JitterBuffer<br/>防抖动/重排序]
        JB --> NACK[NACK/RTX 重传]
        JB --> DEC[解码<br/>VP8/H264/Opus]
        DEC --> REN[渲染/播放]
    end
    SEND -->|"RTP 包<br/>含 seq/ts/ssrc/扩展头"| RECV
    RECV -.->|"RTCP NACK"| SEND
```

- **RTP 头**：`seq`（丢包检测）、`ts`（时间戳/抖动）、`ssrc`（流标识）、`marker`（帧边界）、`cc`（CSRC）。
- **RTP 头扩展**：`abs-send-time`（发送时间，用于延迟梯度）、`twcc`（传输级拥塞控制反馈）、`mid/rid`（Simulcast 层标识）。
- **JitterBuffer**：把抖动/乱序包恢复成有序。
- **NACK/RTX**：接收端上报丢包，发送端重传；**FEC**：异或前向纠错，适合随机少量丢包。
- **NetEQ**（音频）防抖动 + 缓冲管理。

QuickMeet 手写实现了 `RtpPacket`/`RtpHeader`/头扩展与 RTCP（PLI/FIR/SR/RR），见 §6.2。

### 2.6 拥塞控制（GCC）

Google Congestion Control（GCC）用**延迟梯度**（`abs-send-time` 头扩展）与**丢失率**联合估计可用带宽，发送端用 **AIMD**（加性增/乘性减）调节码率：

```mermaid
flowchart LR
    RX[接收端] -->|"RTCP TWCC / RR<br/>丢包率+时延"| EST[带宽估计器]
    EST -->|"estimated_bw"| AIMD[AIMD 速率控制器]
    AIMD -->|"target_bitrate"| ENC[编码器]
    ENC -->|"码率调整"| TX[发送端]
```

QuickMeet 的 `qm-sfu::bwe` 实现了 `BweEstimator`、`AimdRateController`、`trendline`（延迟梯度）、`twcc`（`RtcpTransportWideCc`）。

### 2.7 SDP 与 JSEP

- **JSEP（JavaScript Session Establishment Protocol）**：offer/answer 状态机。
- **SDP（Session Description Protocol）**：描述媒体段（`m=`）、编解码（`rtpmap`）、候选（`a=candidate`）、指纹（`a=fingerprint`）。

```mermaid
stateDiagram-v2
    [*] --> Stable
    Stable --> HaveLocalOffer: setLocalDescription(offer)
    HaveLocalOffer --> Stable: setRemoteDescription(answer)
    Stable --> HaveRemoteOffer: setRemoteDescription(offer)
    HaveRemoteOffer --> Stable: setLocalDescription(answer)
    HaveLocalOffer --> Stable: 失败/取消
```

### 2.8 编解码器

| Codec | 用途 | 关键属性 | 本项目实现 |
|---|---|---|---|
| **VP8** | 视频（默认） | 关键帧检测：P 位（payload 首字节 bit0）+ 帧头 3 字节 | `impls/vp8.rs` |
| **H.264** | 视频 | 关键帧 = IDR NAL（`nal_unit_type==5`） | `impls/h264.rs` |
| **Opus** | 音频 | 20ms 帧、48kHz、声道 | `impls/opus.rs` |

### 2.9 RTP 头扩展（本项目用到）

| 扩展名 | 用途 |
|---|---|
| `abs-send-time` | 发送端时间戳，GCC 延迟梯度输入 |
| `twcc` | 传输级拥塞控制反馈 |
| `mid` | Media Identification（多流区分） |
| `rid` | RTP Stream ID（Simulcast 层标识） |

### 2.10 数据通道（SCTP）

`RTCDataChannel` 走 **SCTP over DTLS**，用于文本聊天、白板、协作等非媒体数据。QuickMeet 的白板/协作/聊天消息经信令 WS 与数据通道双路径（见 §4.2）。

---

## 3. 项目架构总览

### 3.1 Workspace 拓扑

```
F:\src\QuickMeet\
├── Cargo.toml                # workspace: 6 成员
├── config/
│   ├── default.toml          # 默认全量配置
│   ├── container.env         # 容器环境变量版
│   └── local.json.example    # 私有化现场覆盖样例
├── crates/
│   ├── qm-common/            # ① 公共基础：配置/日志/存储/错误
│   ├── qm-signaling/         # ② 信令：WS 协议/JWT/房间/ICE 网关/SIP/白板/审计
│   ├── qm-media/             # ③ 媒体：PeerConnection/RTP/Codec/MCU/AI
│   ├── qm-sfu/               # ④ SFU：路由/转发/带宽/Simulcast/E2EE/恢复
│   ├── qm-cluster/           # ⑤ 集群：NATS 心跳/调度/房间迁移
├── demos/
│   └── qm-demo/              # ⑥ 可执行：CLI + Hub(转发) + interop(互通网关)
├── web/
│   ├── room/index.html       # 完整会议室（对标 Jitsi Meet）
│   ├── interop/index.html    # 本地互通验证页
│   └── sdk/                  # quickmeet-sdk.js / virtual-bg.js / cv-overlay.js
├── clients/                  # Tauri 桌面壳 + 客户端矩阵说明
└── docs/                     # 本手册 + RUNBOOK/CLUSTER_DESIGN/SFU_DESIGN
```

### 3.2 分层依赖图

```mermaid
flowchart TB
    APP["demos/qm-demo<br/>(可执行: CLI/Hub/interop)"]
    MEDIA["crates/qm-media<br/>PeerConnection·RTP·Codec·MCU·AI"]
    SIGNAL["crates/qm-signaling<br/>WS信令·JWT·房间·ICE网关·SIP"]
    SFU["crates/qm-sfu<br/>Router·Forwarding·BWE·Simulcast·E2EE·Recovery"]
    CLUSTER["crates/qm-cluster<br/>NATS·调度·迁移"]
    COMMON["crates/qm-common<br/>Config·Log·Storage·Error"]
    WBRTC["webrtc-rs<br/>(外部依赖, feature=webrtc)"]

    APP --> MEDIA
    APP --> SIGNAL
    APP --> SFU
    APP --> CLUSTER
    APP --> COMMON
    MEDIA --> COMMON
    MEDIA -.->|"feature=webrtc"| WBRTC
    SIGNAL --> COMMON
    SFU --> COMMON
    CLUSTER --> COMMON
```

**分层规则**：`qm-common` 是唯一叶子依赖；`qm-media` 通过 feature `webrtc` 可选依赖 webrtc-rs（默认关闭，零外部 C 工具链）；`qm-sfu` **不依赖 webrtc-rs**（纯转发逻辑，可独立测试）。

### 3.3 数据面 vs 控制面

```mermaid
flowchart LR
    subgraph Control["控制面（信令）"]
        WS[WS 信令 qm-signaling]
        AUTH[JWT 鉴权 auth.rs]
        ROOM[房间管理 rooms.rs]
        ICEGW[ICE 网关 ice_gateway.rs]
    end
    subgraph Data["数据面（媒体）"]
        HUB[Hub 转发 qm-demo/hub.rs]
        SFU[SFU 转发 qm-sfu]
        MCU[MCU 混流 qm-media/mcu_engine]
        PC[PeerConnection webrtc-rs]
    end
    WS --> ROOM
    AUTH --> ROOM
    ICEGW --> PC
    PC --> HUB
    HUB -->|"--sfu"| SFU
    HUB -->|"--mcu"| MCU
```

**核心切换点**：`Hub`（`demos/qm-demo/src/hub.rs`）的 `with_mcu` 标志——`true` 时把帧喂给 `McuEngine::feed_video`（MCU 主路径），`false` 时走 `Forwarding` 转发（SFU 主路径）。由 CLI `--sfu`/`--mcu` 决定。

---

## 4. 各 Crate 模块实现详解

## 4.1 `qm-common` — 公共基础

### 4.1.1 配置加载（`config.rs`）

`AppConfig`（顶层，9 段配置）通过**三级合并**加载，优先级：**代码默认值 < 环境变量（`QM_` 前缀）< `config.toml`/`local.json` 文件**：

```mermaid
flowchart LR
    D[代码默认值<br/>AppConfig::default] --> C[合并]
    E[环境变量 QM_*<br/>from_env] --> C
    F[配置文件<br/>default.toml + local.json] --> C
    C --> OUT[最终 AppConfig]
```

关键函数：`AppConfig::from_env()` → `AppConfig::load_toml()` → `AppConfig::init()`（`config::init(&dir)`，默认目录 `./config`）。

> ⚠️ **环境变量前缀是 `QM_`，不是 `QUICKMEET_`**；且**只按第一个 `_` 分层**：`QM_MEDIA_SIGNALING_PORT` → `media.signaling_port`（不是 `media.signaling.port`）。写错字段名直接报错，不静默忽略。

### 4.1.2 日志 / 存储 / 错误

- `logging.rs`：`init()` 用 `env_logger`（`RUST_LOG` 或 `QM_LOG`），`LogLevel` 枚举。
- `storage.rs`：`Storage` 抽象（`kv_get/kv_put`），内存 `MemoryStore`；`persistent`（`QM_DATA_DIR` JSON）与 `session_store`（会议会话持久化）。
- `error.rs`：`QmError`（`Config/WebSocket/Json/Ice/Sdp/Media/Sfu/Cluster/Io`）+ 统一 `Result<T>`。

## 4.2 `qm-signaling` — 信令与房间

### 4.2.1 WebSocket 信令协议（`ws.rs`）

JSON 报文核心字段（`WsRequest`）：`t`（类型）、`room`、`peer`、`to`、`sdp`、`kind`、`candidate`、`seq`。消息类型：

```mermaid
flowchart TB
    subgraph 信令消息类型
    M1[hello / hello-ack]
    M2[join / joined]
    M3[leave]
    M4[offer / answer]
    M5[ice-candidate]
    M6[rename]
    M7[mute / unmute]
    M8[screen-share]
    M9[chat]
    M10[whiteboard]
    M11[collab]
    M12[sip-dial]
    M13[audit]
    M14[error]
    end
```

`WsRouter::dispatch()` 按 `t` 分发；`WsState` 持有 `HashMap<RoomId, WsRoom>` + 连接计数 + `AuthConfig` + `Storage`；`fan_out()` 向房间内其他成员 fan-out。

示例报文（来自 `ws.rs` 文档注释）：

```json
{"t":"offer",  "room":"qm-1024", "peer":"client-a", "seq":2, "to":"client-b", "sdp":"v=0\no=...\n", "kind":"offer"}
{"ok":true, "to":"client-b", "from":"client-a", "type":"ice", "candidate":"...", "seq":4}
```

### 4.2.2 JWT 鉴权（`auth.rs`）

`verify()` 解析 `Bearer` token，校验 `iss/aud/exp`；`check_subject_domain` 校验 `sub` 域名白名单。`Identity{user_id,display_name,domain,role}`。`jwt_active=false` 跳过（开发模式）。

### 4.2.3 房间生命周期（`rooms.rs`）

`Room`（`room_id/members/created_at/last_active/grace_until/is_approved`），`join()`（容量 + 审批）、`leave()`（`grace_until` 宽限期 + 空房回收）、`snapshot()`、`count()/is_empty()/touch()`。

### 4.2.4 ICE 网关与静态页（`ice_gateway.rs`）

`IceGatewayState`（`for_local/listen_port/register/set_remote_addr/all_sessions`），`candidate_is_complete`（STUN 收敛判定）、`normalize_mdns`（mDNS `.local` 解析）。**同时兼作静态页服务**：`GET /` 与 `/interop/index.html` → 本地验证页；`GET /meet` → 完整会议室。HTML 用 `include_str!` **编译期内嵌**（`ice_gateway.rs:1178+`），不依赖运行时静态文件。

### 4.2.5 扩展：SIP / 白板 / 协作 / 审计

- `sip_bridge.rs`：`SipCall` 状态机（`dialing/ringing/active/terminated`），`sip-dial/sip-hangup` 信令 → 外部 SIP 端点。
- `whiteboard.rs`：`WhiteboardOp`（`draw/erase/clear/undo`，`stroke_id` + 点坐标 + `color/width`）。
- `collab.rs`：`CollabMsg`（`cursor/selection/annotation`，`peer_id`）。
- `audit.rs`：`AuditEvent`（`join/leave/kick/rename/mute/screen/sip/collab`，`actor_id/target_id/timestamp` → `Storage`）。
- `codec_id.rs`：`CodecId`（`H264/Vp8/Opus/Audio/AudioOpus/Video`）+ `from_mime()`/`payload_type`。

## 4.3 `qm-media` — 媒体引擎

### 4.3.1 PeerConnection（`peer_connection.rs`）

直接使用 webrtc-rs。核心类型：

- `StreamConfig`：`audio(frame_bytes)` / `video(stream, frame_bytes)` 构造器，`rtp_pt`、`mtu`。
- `PeerConnectionReport`：`bytes_sent/bytes_received/frames_sent/frames_received/negotiated_codecs`。
- `rtc_configuration()` / `rtc_configuration_with_ice(ice_servers)` → `RTCConfiguration`（私有化默认 `ice_servers` 空，只 host candidate）。
- `new_pair(streams)` / `new_pair_with_config(streams, cfg)`：创建双向 `PeerConnection` 对。
- `negotiate(pair)`：`SetLocalDescription` → 交换 → `SetRemoteDescription`。
- `exchange_candidates_until_connected(pair, timeout)`：交换 ICE candidate 直到 `both_connected()`（ICE + DTLS 建立）。
- `attach_handlers`：挂 `OnICECandidate/OnTrack/OnConnectionStateChange`。
- `default_api()` / `default_api_no_mdns()`：MediaEngine API 工厂（`no_mdns` 版用于内网，避免 mDNS 解析延迟）。
- `run(streams, frames)`：完整闭环（建对→协商→交换候选→收发帧→报告）。

### 4.3.2 浏览器互操作节点（`browser_node.rs`）

`BrowserNode` 桥接 webrtc-rs `PeerConnection` 与浏览器 `RTCPeerConnection`：

- `new(..., payload_cb)`：建 PC，`writers: Vec<Arc<TrackLocalStaticRTP>>` 与 `streams` 按序一一对应。
- `apply_offer(offer_sdp)` / `local_sdp()` / `drain_ice_candidates()` / `add_remote_candidate_init()`：SDP/ICE 交换。
- `push_frames(frames, stream)` / `push_frame_to_writer(writer_index, frame)` / `push_bytes_to_writer()`：注入帧。
- `report()`：`PeerConnectionReport`（字节/帧计数）。
- `make_payload_cb`：把远端 `RTPPacket` 转发到 Hub 转发层（`payload_cb`）。

### 4.3.3 RTP/RTCP（`rtp.rs`）—— 手写

- `RtpPacket{header,payload}`，`RtpHeader{seq,ts,ssrc,marker,cc}`。
- 头扩展 `RtpHeaderExtension`：`abs-send-time`、`twcc`、`mid`、`rid`。
- RTCP：`RtcpPacket`（`SenderReport/ReceiverReport/PLI/FIR`）、`parse_rtcp/serialize_rtcp`、`pli_packet(ssrc)`。

### 4.3.4 Codec 抽象（`codec.rs` / `codec_negotiation.rs` / `registry.rs`）

- `Codec` trait：`encode_packet/decode_packet/is_keyframe`。
- `CodecKind`：`H264/Vp8/Opus`。
- `negotiate_codecs(offer_mimes, local_mimes)`：选择共同支持编解码（优先级排序）+ `pick_payload_type`。
- `MediaRegistry`：按 `CodecKind` 登记 `Codec` 实现工厂（`register_capability/lookup`）。

### 4.3.5 帧聚合（`bitstream.rs` / `frame.rs`）

- `BitReader`：`read_bit/read_bits/read_ue/read_se/skip`，用于 VP8/H.264 头解析。
- `Frame{pts,keyframe,payload,track}`，`FrameAggregator`：按 `ssrc+ts` 聚合 RTP 片段为帧（`add_packet→take_frame`）。

### 4.3.6 Codec 实现（`impls/`）

| 模块 | 实现 |
|---|---|
| `h264.rs` | `H264Packet`（NAL 切分），`is_keyframe`=IDR NAL（`nal_unit_type==5`），帧聚合为 AU |
| `opus.rs` | `OpusPacket`（20ms 帧，`encode/decode`），`frame_rate/channels` |
| `vp8.rs` | `Vp8Packet`（`descriptor` 解析 `S/N/PartitionID`），`is_keyframe`=P 位 + 帧头 3 字节 |

### 4.3.7 MCU 控制器（`mcu.rs`）

`McuLayout` 枚举（`SideBySide`/`Grid2x2`/`Grid3x3`/`SpeakerSpotlight`）、`McuConfig`（`width/height/fps/video_bitrate_kbps/audio_bitrate_kbps/layout`）、`McuEngineHandle::start(cfg) -> (engine, out_rx)`。`build_ffmpeg_args` 按布局生成 `xstack` 滤镜。

### 4.3.8 真实 MCU 混流引擎（`mcu_engine.rs`）

> 这是本项目**最复杂、最有价值**的模块：不是模拟混流，而是**真实 ffmpeg 混流**，且已通过端到端验证（2 路 xstack 合成、双 tab 15fps 解码、单条合成视频轨）。

**端口常量**：`INPUT_PORT_BASE=16000`、`INPUT_PORT_STEP=2`（RTCP 占 `P+1`）、`OUTPUT_PORT=16500`；第 i 路输入端口 = `16000 + i*2`。

**核心结构**：

```rust
pub struct McuEngineConfig {
    pub room_id: String,
    pub layout: McuLayout,
    pub width: u32, pub height: u32, pub fps: u32,
    pub video_bitrate_kbps: u32, pub audio_bitrate_kbps: u32,
    pub ffmpeg: String, // 默认 "ffmpeg"（走 PATH），可用 QM_FFMPEG 覆盖
}
pub struct McuEngine { /* ffmpeg 子进程、输入/输出端口、out_frames 计数、active_slot_signature */ }
```

**关键方法**：
- `slot_for(name)`：为参与者分配输入 slot（`slot_count/participant_count/active_inputs`）。
- `feed_video/feed_audio`：写包到对应 slot 输入端口（`127.0.0.1:INPUT_PORT_BASE+slot`）。
- `ensure_engine()`：按 `active_slot_signature`（bitmask，精确判断哪些 slot 活跃）决定 ffmpeg 拉起方式——单路直通（`[0:v]copy[vout]`）vs 多路 `xstack`（`filter_complex` 动态拼接，按 `McuLayout` 生成网格）。
- `read_output/write_input_sdp`：ffmpeg 子进程 stdin/stdout 管道。
- `output_frames()`：合成输出帧计数（运行时监控）。
- `stop()`：杀 ffmpeg 子进程。

**ffmpeg 命令组装**（`ensure_engine`）：

```
-hide_banner -loglevel warning -rw_timeout 30000000
[-protocol_whitelist file,crypto,udp,rtp -i {tmp}/qm_mcu_in_{port}.sdp]  # 每路输入
-filter_complex "N路: [0:v]copy[vout] 或 {v}xstack=inputs=N:layout=... "
-c:v libvpx -deadline realtime -cpu-used 8 -r {fps} -b:v {k}k -g 15
-f rtp -sdp_file {tmp}/qm_mcu_out_{room}.sdp rtp://127.0.0.1:16500
```

**VP8 关键帧探测闸门（根因修复，务必理解）**：

ffmpeg `-f rtp` 要在探测期收到**关键帧**才能解出流宽高（否则报 `Could not find codec parameters ... unspecified size`），且该结论在探测期结束不可逆；xstack 拿不到尺寸 → `Error initializing filters` → 合成永久停摆。单输入 `[0:v]copy` 不需要尺寸能出帧，掩盖了该问题。

**修复**：加 `vp8_is_keyframe`（VP8 payload 首字节 bit0 = P 位）闸门——探测期内每个 slot **只放行第一个关键帧、丢弃增量帧**，保证 ffmpeg 在每个输入上看到的第一个包必是关键帧。

```mermaid
flowchart TB
    A[RTP 包到达 slot] --> B{探测期内?}
    B -->|否| F[直接写入 slot 端口]
    B -->|是| C{该 slot 已见关键帧?}
    C -->|是| D[丢弃增量帧]
    C -->|否| E{vp8_is_keyframe?}
    E -->|是| F
    E -->|否| D
```

**数据流（MCU 模式）**：

```mermaid
flowchart LR
    A["浏览器 A<br/>VP8 RTP"] -->|"UDP:16000"| FF[ffmpeg 混流]
    B["浏览器 B<br/>VP8 RTP"] -->|"UDP:16002"| FF
    FF -->|"解码→xstack 合成→libvpx 重编码"| OUT["UDP:16500<br/>单路合成 RTP"]
    OUT --> RUST[Rust UdpSocket 读回]
    RUST -->|"write_rtp 广播"| SUB[所有订阅者]
```

**已修复的三个根因**（记录在案，防止回退）：

1. **`-analyzeduration/-probesize` 吃掉关键帧** → 已删除该参数。
2. **slot 集合只按 count 判断、不按哪几个 slot** → 改为 `active_signature` bitmask 精确判断。
3. **探测期关键帧闸门缺失**（2 路 xstack 不产帧的根因）→ 加 `vp8_is_keyframe` + `keyframe_seen`。

**配套修复**：`interop.rs` 报表 task 检测 `out_frames` 未增长时每 2s 反复发 PLI；`ensure_engine` spawn 失败时清零状态强制下次重试。

### 4.3.9 Egress / AI（`egress.rs` / `ai_vision.rs`）

- `egress.rs`：`EgressJob{ffmpeg_args, ai_base_url}`，默认 `http://127.0.0.1:3000/v1`，**公网地址返回错误** `"ai_base_url must point to a local or private LAN SiliconFlow endpoint"`（私有化硬约束）。
- `ai_vision.rs`：`VisionAnalyzer::analyze_frame`（人脸/人数检测接口，对接 `cv-overlay`）。

### 4.3.10 测试资产（`codec_assets.rs`）

`VP8_FRAMES/H264_FRAMES/OPUS_PACKETS` 用 `include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), ...))` 从 `assets/` 加载。

## 4.4 `qm-sfu` — 选择性转发单元

> 注意：`qm-sfu` **不依赖 webrtc-rs**，是纯转发/控制逻辑（可独立单测）。深度分析报告指出当前**主程序未直接调用**（生产主路径是 `qm-demo/hub.rs`），但模块完整实现。

| 模块 | 职责 | 核心类型 |
|---|---|---|
| `router.rs` | 按 `room_id` 路由 inbound RTP | `SfuRouter`/`SfuRoom`（`register/route/drop`） |
| `forwarding.rs` | 帧转发给订阅者 + 选层 | `Forwarding`（`select_simulcast_layer`） |
| `pipeline.rs` | 编解码管线 | `Pipeline`（`push_packet→depacketize→frame→repacketize`）、`PipelineStage` |
| `bwe.rs` | GCC 带宽估计 | `BweEstimator`/`AimdRateController`/`trendline`/`RtcpTransportWideCc` |
| `simulcast.rs` | 多层自适应 | `SimulcastLayer`（`L0/L1/L2`、`rid`、`quality`）、`select_layer(bw)` |
| `e2ee.rs` | 端到端加密 | `E2ee`（`encrypt/decrypt`）、`Ratchet`、`FrameCrypto`、`E2eeKey` |
| `hwaccel.rs` | 硬件加速探测 | `HwAccel`（`decoder_type`、`ffmpeg_hw`：`D3D11VA/VAAPI/CUDA`） |
| `capacity.rs` | 容量管控 | `CapacityManager`（`admit/limit`，`max_rooms/max_participants`） |
| `ice.rs` | SFU 侧 ICE | `IceController`（`handle_candidate/select_pair`） |
| `recovery.rs` | 丢包恢复 | `Recovery`（`NackQueue`、`Fec`、`keyframe_request→PLI`） |
| `track.rs` | 轨道状态 | `SfuTrack`（`ssrc/codec/layers/last_keyframe/on_keyframe_needed`） |

**Simulcast 分层**（`select_layer(bw)` 按带宽选层）：360p/720p/1080p 三层，无人订阅自动停推（Dynacast，省上行带宽）。

## 4.5 `qm-cluster` — 分布式集群（NATS）

> 基于 **core NATS**（不启用 JetStream），subject 规划 `qm.<cluster_id>.<type>.*`。

| 模块 | 职责 | 核心类型 |
|---|---|---|
| `cluster.rs` | 节点生命周期 + gossip 心跳 + 选主 | `Cluster`（`node_id/peers/start/stop/elect_leader`） |
| `server.rs` | 对等节点 RPC | `ClusterServer`（`listen/handle_peer`） |
| `state.rs` | 共识状态 | `ClusterState`（`rooms/node_load/leader/epoch`，`snapshot/apply`） |
| `bus.rs` | 事件通道 | `ClusterBus`（`NodeJoin/NodeLeave/RoomMigrate`，`publish/subscribe`） |
| `cascade.rs` | 级联迁移 | `Cascade`（`migrate_room/claim/release/replicate`）、`RoomMigration` 状态机 + `epoch` |

```mermaid
flowchart LR
    subgraph Cluster["NATS 集群"]
        N1[node-1 8080/8081]
        N2[node-2 8082/18081]
        N3[listener-1 旁听分发]
    end
    N1 <-->|"hb.* 心跳 5s"| N2
    N2 <-->|"hb.*"| N3
    N3 <-->|"hb.*"| N1
    N1 -->|"room.migrate"| N2
    N2 -->|"room.replicate"| N3
```

**故障迁移时序**：心跳间隔 5s × 判死阈值 2 次 = 判死窗口 10s → `failover_target_secs=10` 迁移 → `join_target_secs=30` 加入。

## 4.6 `demos/qm-demo` — 可执行入口

### 4.6.1 CLI（`main.rs`）

全部参数（clap derive）：

| 参数 | 类型/默认 | feature 门控 |
|---|---|---|
| `--config <dir>` | String, `"./config"` | 无 |
| `--signal` | bool | 无（信令模式） |
| `--bind <host>` | Option<String> | 无（优先于 `network.bind_host`） |
| `--cluster` | bool | 无（接 NATS） |
| `--frames <n>` | u32, `10` | 无 |
| `--json-report` | bool | 无 |
| `--interop` | bool | `webrtc` |
| `--room <s>` | String, `"interop"` | `webrtc` |
| `--stream <s>` | String, `"camera"` | `webrtc`（camera=VP8 / screen=H.264） |
| `--h264` | bool | `webrtc` |
| `--duration <s>` | u64, `300` | `webrtc` |
| `--mcu` | bool | `webrtc`（启用 ffmpeg 混流） |

**启动流程**：解析 CLI → 合并 `AppConfig::init()` → 初始化 logging → 若 `--interop` 调 `run_interop_session()`，否则启动信令 WS + `Hub`（SFU 模式）或 `McuEngine`（MCU 模式）。

### 4.6.2 Hub 转发层（`hub.rs`）

`Hub{nodes, rooms, on_payload}`，`HubStats{bytes_in/bytes_out/frames_in/frames_out/active_nodes}`，`request_pli(ssrc)`（生成 PLI RTCP 包并 `write_rtcp`）、`stats_line()`。**MCU 切换点**：`with_mcu` 为 true 时帧喂给 `McuEngine::feed_video`，否则走 `Forwarding` 转发。

### 4.6.3 互操作网关（`interop.rs`）

`run_interop_session(ice_servers)`：`new_pair_with_config` → `negotiate` → `exchange_candidates_until_connected`，启动报告 task（周期性打印 `PeerConnectionReport`：字节/帧计数、往返时延）。`build_streams(stream, h264)`：camera=VP8 / screen=H.264 目标。

**端口推导**（`main.rs` + `lib.rs`）：interop 网关 = `media_port + 3`（=8083）；信令模式 ICE 网关 = `signaling_port + ICE_GATEWAY_OFFSET(=2)`（=8083）。两条推导默认值巧合相同，但公式不同。

## 4.7 `web/` — 前端

- `web/room/index.html`：完整会议室（对标 Jitsi Meet：会前设备预览、宫格/演讲者主舞台、屏幕共享、举手/投票、白板、虚拟背景、机器视觉检测框、本地 AI 纪要）。
- `web/interop/index.html`：本地互通验证页。
- `web/sdk/`：`quickmeet-sdk.js`（自动 ICE Restart）、`virtual-bg.js`、`cv-overlay.js`。
- 嵌入方式：**`include_str!` 编译期内嵌**（`ice_gateway.rs:1178+`，路由 `GET /meet`、`GET /`），无运行时静态文件依赖。
- 客户端：`clients/` 含 Tauri 桌面壳（`src-tauri/src/main.rs`）与全平台矩阵（Web/Tauri/Flutter/Kotlin/Swift/Rust CLI）。

---

## 5. 关键数据流与调用链

### 5.1 浏览器接入（SFU/信令流）

```mermaid
sequenceDiagram
    autonumber
    participant B as 浏览器(RTCPeerConnection)
    participant S as qm-signaling(WS信令+ICE网关)
    participant H as Hub(转发)
    participant SFU as qm-sfu(转发)
    B->>S: join(room) / offer(SDP)
    S->>B: joined / offer(SDP)广播
    B->>S: ice-candidate
    S->>B: ice-candidate(经ice_dispatch路由)
    Note over B,S: ICE+DTLS 收敛
    B->>S: 媒体包(VP8 RTP over SRTP/UDP)
    S->>H: BrowserNode.payload_cb
    H->>SFU: Forwarding.forward
    SFU->>H: 帧转发给订阅者
    H->>B: write_rtp
```

### 5.2 1:1 互通（interop 模式）

```mermaid
sequenceDiagram
    autonumber
    participant A as PeerConnection A
    participant G as run_interop_session
    participant B as PeerConnection B
    A->>G: new_pair_with_config(streams)
    G->>A: negotiate(offer/answer)
    G->>B: negotiate
    G->>A: exchange_candidates_until_connected
    G->>B: exchange_candidates_until_connected
    Note over A,B: both_connected() = ICE+DTLS 建立
    A->>B: 媒体帧(Vp8/Opus)
    B->>A: 媒体帧
    G-->>A: 报告task打印PeerConnectionReport
```

### 5.3 MCU 混流（`--mcu` 模式）

```mermaid
sequenceDiagram
    autonumber
    participant A as 参与者 A
    participant B as 参与者 B
    participant H as Hub(with_mcu)
    participant E as McuEngine
    participant F as ffmpeg
    participant Sub as 订阅者
    A->>H: frame
    B->>H: frame
    H->>E: feed_video(slot0 / slot1)
    E->>F: 写 UDP:16000 / 16002
    F->>F: 解码→xstack→libvpx重编码
    F->>E: UDP:16500 合成RTP
    E->>Sub: write_rtp 广播单路合成流
```

### 5.4 集群房间迁移（故障转移）

```mermaid
sequenceDiagram
    autonumber
    participant M as node-1(主)
    participant N as node-2(从)
    participant B as NATS Bus
    loop 心跳 5s
        M->>B: publish hb.node-1
        N->>B: publish hb.node-2
    end
    M->>B: publish hb.node-1 (异常停止)
    N->>B: 判死(10s) 未收到node-1心跳
    N->>B: publish room.migrate
    N->>N: Cascade.migrate_room(claim/release/replicate)
```

---

## 6. WebRTC 在本项目中的实现方式

### 6.1 直接使用 webrtc-rs 的部分

| 使用点 | 说明 |
|---|---|
| `webrtc::PeerConnection` | `peer_connection.rs`/`browser_node.rs` 建 PC |
| `webrtc::PeerConnectionConfig` | `rtc_configuration_with_ice` 构造 ICE/DTLS 配置 |
| `webrtc::ice_transport::ice_server::RTCIceServer` | QuickRelay STUN/TURN 注入 |
| `webrtc::MediaEngine` | `default_api()`/`default_api_no_mdns()` 工厂 |
| `webrtc::track::track_local::track_local_static_rtp::TrackLocalStaticRTP` | `BrowserNode.writers` 出向轨道 |
| `webrtc::rtp_transceiver` | 收发 transceiver |

### 6.2 手写替代实现（不依赖 webrtc-rs）

| 模块 | 手写内容 |
|---|---|
| `rtp.rs` | `RtpPacket`/`RtpHeader`/头扩展、RTCP（`SenderReport/ReceiverReport/PLI/FIR`）、`parse_rtcp/serialize_rtcp`、`pli_packet` |
| `codec.rs` | `Codec` trait（`encode/decode/is_keyframe`） |
| `bitstream.rs` | `BitReader` 位流解析（`read_ue/read_se`） |
| `frame.rs` | `Frame` + `FrameAggregator`（RTP 片段→帧） |
| `impls/{h264,opus,vp8}.rs` | 各 Codec 的 Packet 编解码与帧聚合 |
| `mcu_engine.rs` | 真实 ffmpeg 混流（见 §4.3.8） |
| `e2ee.rs` | 端到端加密（`Ratchet` 密钥链） |
| `bwe.rs` | GCC 带宽估计（`trendline`/`AimdRateController`） |

### 6.3 为何手写 RTP/Codec

1. **私有化最小依赖**：默认 feature 不拉 webrtc-rs，可零外部 C 工具链构建。
2. **内网确定性**：避免 mDNS/STUN 开销，`default_api_no_mdns()` 直接用 host candidate。
3. **帧级控制**：`FrameAggregator` 按 `ssrc+ts` 精确聚合，为 MCU 混流提供**帧级**输入（ffmpeg 需要整帧而非 RTP 分片）。
4. **可测性**：`codec_assets.rs` 用真实 VP8/H.264/Opus 资产做单元级编解码验证。

### 6.4 从协议到实现的映射表

| WebRTC 概念 | QuickMeet 实现 | 类型 |
|---|---|---|
| PeerConnection | `qm-media::peer_connection::Pair` | 复用 webrtc-rs |
| ICE 收集/连通 | `rtc_configuration_with_ice` + `exchange_candidates_until_connected` | 复用 webrtc-rs |
| DTLS-SRTP | `PeerConnectionConfig` 自动 | 复用 webrtc-rs |
| RTP 封包/解包 | `qm-media::rtp::RtpPacket` | 手写 |
| RTCP PLI/FIR | `qm-media::rtp::pli_packet` | 手写 |
| VP8 关键帧检测 | `impls/vp8.rs::is_keyframe` | 手写 |
| H.264 IDR 检测 | `impls/h264.rs::is_keyframe` | 手写 |
| 帧聚合 | `frame.rs::FrameAggregator` | 手写 |
| 拥塞控制 GCC | `qm-sfu::bwe` | 手写 |
| Simulcast 选层 | `qm-sfu::simulcast::select_layer` | 手写 |
| E2EE | `qm-sfu::e2ee` | 手写 |
| 丢包恢复 NACK/FEC | `qm-sfu::recovery` | 手写 |
| MCU 混流 | `mcu_engine.rs`（ffmpeg xstack） | 真实 ffmpeg |

---

## 7. 端口 / 配置 / 构建矩阵

### 7.1 默认端口

| 服务 | 默认端口 | 说明 |
|---|---|---|
| 信令 WS | `8443`（WSS）/ `8080`（WS，`wss_required=false`） | `media.signaling_port` / `--port` |
| 媒体 UDP | `16000` | `media.port` / `--media-port` |
| ICE 网关（HTTP 兼静态页） | `8081` | `signaling_port + 2`（`ICE_GATEWAY_OFFSET`） |
| interop 网关 | `8083` | `media_port + 3` |
| MCU 网关 | `18080` | `--mcu-port` |
| MCU ffmpeg 输入 | `16000 + i*2`（RTCP `+1`） | `INPUT_PORT_BASE=16000`、`STEP=2` |
| MCU ffmpeg 输出 | `16500` | `OUTPUT_PORT` |
| NATS | `4222` | `cluster.port` |

### 7.2 构建矩阵

| 命令 | 说明 |
|---|---|
| `cargo build --release` | 默认（无 webrtc，零 C 工具链） |
| `cargo build --release --features webrtc` | 启用 webrtc-rs 集成（需 MSVC） |
| `cargo test --workspace` | 全量回归 |
| `cargo test -p qm-media --features webrtc -- --ignored -- --nocapture` | MCU e2e（需 ffmpeg） |

---

## 8. 测试与验证体系

| 测试 | 位置 | 验证目标 |
|---|---|---|
| `mcu_engine_produces_frames` | `qm-media/tests/mcu_engine_e2e.rs` | MCU 闭环：slot0 → ffmpeg 读入 → 重编码 → 输出 → `out_rx` 读回 ≥5 帧 |
| `quickmeet_webrtc_pair_with_quickrelay_stun` | `qm-media/tests/quickrelay_interop.rs` | ICE+DTLS 连通（STUN `stun:127.0.0.1:13478`） |
| ws 协议单测 | `qm-signaling/src/ws.rs` | offer/answer/ice 报文分发、广播 |
| codec 资产单测 | `qm-media` 各 impl | VP8/H.264/Opus 编解码 + 关键帧检测 |
| 全量回归 | `cargo test --workspace` | 260+ 测试 |

---

## 9. 安全与私有化约束

| 约束 | 实现 |
|---|---|
| 内网优先 | `[network] cidrs=["192.168.0.0/24"]`，`bind_host="192.168.0.10"` |
| ICE 无第三方 | 默认 `ice_servers` 空，只 host candidate |
| JWT 鉴权 | `[auth] enabled/jwt_secret(≥32字节)/jwt_algorithm=HS256` |
| WSS/TLS | `[auth.tls] enabled/cert_file/cert_pem/self_signed`，`min_tls_version=1.2` |
| AI 私有化 | `ai.base_url` 必须本地/内网，公网返回错误 |
| E2EE | `qm-sfu::e2ee` 密文透传 |
| 数据本地 | `storage.data_dir="./data/meetings"`，`encrypted` 可选 |

---

## 10. 附录

### 10.1 术语表

| 缩写 | 全称 | 说明 |
|---|---|---|
| SFU | Selective Forwarding Unit | 选择性转发单元 |
| MCU | Multipoint Control Unit | 混流单元 |
| ICE | Interactive Connectivity Establishment | 连通性建立 |
| STUN | Session Traversal Utilities for NAT | NAT 映射发现 |
| TURN | Traversal Using Relays around NAT | 中继兜底 |
| SRTP | Secure RTP | 加密 RTP |
| SCTP | Stream Control Transmission Protocol | 数据通道传输 |
| JSEP | JavaScript Session Establishment Protocol | offer/answer 状态机 |
| GCC | Google Congestion Control | 拥塞控制 |
| NACK | Negative ACK | 丢包重传请求 |
| FEC | Forward Error Correction | 前向纠错 |
| PLI | Picture Loss Indication | 关键帧请求 |
| RTX | Retransmission | 重传 |
| TWCC | Transport-wide Congestion Control | 传输级拥塞反馈 |
| E2EE | End-to-End Encryption | 端到端加密 |

### 10.2 关键文件索引

| 路径 | 职责 |
|---|---|
| `crates/qm-common/src/config.rs` | 配置加载（三级合并） |
| `crates/qm-signaling/src/ws.rs` | WS 信令协议 + 路由 |
| `crates/qm-signaling/src/rooms.rs` | 房间生命周期 |
| `crates/qm-signaling/src/ice_gateway.rs` | ICE 网关 + 静态页服务 |
| `crates/qm-media/src/peer_connection.rs` | webrtc-rs PeerConnection 封装 |
| `crates/qm-media/src/browser_node.rs` | 浏览器互操作节点 |
| `crates/qm-media/src/mcu_engine.rs` | 真实 ffmpeg 混流引擎 |
| `crates/qm-sfu/src/{bwe,simulcast,e2ee,recovery}.rs` | SFU 核心控制逻辑 |
| `crates/qm-cluster/src/{cluster,cascade}.rs` | 集群与迁移 |
| `demos/qm-demo/src/main.rs` | CLI 入口 |
| `demos/qm-demo/src/hub.rs` | 转发 Hub + MCU 切换点 |
| `demos/qm-demo/src/interop.rs` | 互操作网关 |
| `config/default.toml` | 默认全量配置 |
| `web/room/index.html` | 完整会议室 |

---

*本文档由 QuickMeet 架构团队维护，与代码同步。涉及功能/逻辑/接口/配置变更须同步更新。*
