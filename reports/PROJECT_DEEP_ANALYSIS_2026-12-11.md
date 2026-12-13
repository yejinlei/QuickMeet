# QuickMeet 深度架构分析

> 代码基线：`main@abab2b5`（2026-12-11）  
> 分析范围：Rust 全部核心 crate、Web 主页面与 SDK、客户端、部署/CI、需求文档及 QuickRelay 上游公开实现。  
> 配套手册：`docs/architecture-manual.html`，包含网络端口、数据包流向、4+1 视图、13 张图和动画。  
> 结论基于静态调用链与本机测试；未执行真实多人浏览器会议、NATS 故障注入、TURN 中继或性能压测的部分均明确标注。

## 一、结论先行

QuickMeet 已经不是“只有一个 WebRTC Hello World”的空项目：它有较完整的房间规则、内网配置校验、JWT/TLS 基础组件、NATS 消息协议、Web 会议界面，以及可真实运行的 webrtc-rs 1:1 音视频链路。双 PeerConnection、摄像头/屏幕/麦克风三轨道测试在本机通过，说明团队已经积累了不少真实互通和排障经验。

但它目前更准确的定位是：**高保真会议交互原型 + 1:1 WebRTC 互通验证器 + 多个可独立测试的控制面/算法模型**，还不是需求描述中的多人 SFU、高可用集群和 AI 会议平台。

最关键的事实是依赖关系断开：

```mermaid
flowchart LR
    WEB[Web / 互通页] --> GW[IceGateway :8083]
    GW --> DEMO[qm-demo interop]
    DEMO --> MEDIA[qm-media / BrowserNode]
    MEDIA --> PC[1 个真实 RTCPeerConnection]

    ROOM[/rooms 房间管理/] --> RM[RoomManager]
    SIG[/room 简化名单与 ACK/] --> MEM[内存计数]
    CLUSTER[qm-cluster] --> NATS[NATS：心跳与归属记录]

    SFU[qm-sfu：轨道/订阅/弱网/容量模型] -.没有生产调用边.-> MEDIA
    RM -.没有与 /session 统一身份和会话.-> GW
    CLUSTER -.没有连接房间、PC 或客户端重连.-> MEDIA

    style SFU fill:#3b2414,stroke:#fbbf24,color:#fde68a
    style CLUSTER fill:#3b2414,stroke:#fbbf24,color:#fde68a
```

因此，当前最大的风险不是“某个算法还不够优”，而是**文档、测试和真实系统边界没有完全对齐**。`qm-sfu` 的 86 个测试、`qm-cluster` 的 19 个测试可以证明模型和协议类型按预期工作，但不能证明真实 RTP 转发、30% 丢包会议体验、200 路并发或 10 秒无损迁移已经验收。

### 成熟度判断

| 维度 | 当前判断 | 依据 |
|---|---|---|
| 1:1 WebRTC 媒体底座 | 可继续演进 | 真实 PC、音视频轨道、DataChannel、ICE/DTLS/SRTP；本机 webrtc feature 测试通过 |
| 房间规则与配置 | 规则较丰富，接入不统一 | 密码、等候室、角色、预约、回收等有测试；HTTP 还存在另一套简化名单 |
| 多人 SFU | 尚未形成真实数据面 | `qm-sfu` 无 WebRTC/socket 依赖，未被主程序调用 |
| 浏览器会议产品 | 高保真 UI 原型 | gateway 可建 1:1 连接；聊天、举手、投票、字幕、AI、录制等多处为本地状态 |
| 安全与私有化 | 有组件，缺少强制边界 | JWT/TLS 未接入实际 HTTP/WS；自报 peer 地址；session 无房间准入 |
| 集群与高可用 | 协调面原型 | NATS 心跳/归属/迁移记录；无 fencing、可靠快照、真实媒体迁移 |
| QuickRelay 协作 | 基础函数与外部组件具备，自动链路未闭合 | 有选择/凭证纯函数；BrowserNode 使用空 ICE servers；真实 TURN 未在本次验收 |
| 录制、AI、SIP、MCU | 参数、数据结构或局部原型 | 未发现从真实媒体到任务执行、存储和回传的完整闭环 |
| 交付与测试 | 单测较好，端到端/部署不足 | 默认 266 项、webrtc 276+1 项通过；all-features Windows 失败；Compose 有启动矛盾 |

## 二、业务目标与项目演进

需求希望覆盖私有化会议、多人音视频、屏幕共享、会议管控、录制转写、AI 视觉、SIP/MCU、多端和大规模旁听。这个目标横跨四类高难度系统：

1. **实时媒体网络**：ICE、NAT、TURN、DTLS/SRTP、拥塞控制、Jitter、NACK/FEC、Simulcast。
2. **分布式控制面**：身份、房间权威状态、成员/权限、路由、容量、租约、故障恢复。
3. **会议产品闭环**：聊天、白板、录制、字幕、纪要、设备管理、多端一致性。
4. **内网交付与合规**：TLS、密钥、审计、数据留存、离线部署、监控和防火墙规划。

从代码痕迹看，项目采用了“先写可测试纯函数和规则，再逐步接 IO”的策略。这让配置校验、房间状态机和算法模型的测试数量很好看，但也产生了一个副作用：**一些模块在缺少真实调用方时，仍容易被按完整能力命名和写进手册**。例如 `forward` 实际是模拟包数，`benchmark` 是算术估计，`migrate` 是插入房间记录，`egress` 是生成 FFmpeg 参数。

这不是说这些工作没有价值。它们可以成为领域模型和验收用例；问题是下一阶段必须把“接线与实测”置于继续增加功能标签之前。

## 三、网络架构的真相

### 3.1 当前实际开放的入口

| 入口 | 协议/端口 | 实际作用 |
|---|---|---|
| `qm-demo --signal` | TCP 8081，HTTP 明文 | `/rooms/*`、单数 `/room/{id}/*`、页面和健康检查；没有 `/session/*`，未接 WS Upgrade/TLS |
| `qm-demo --interop` | 默认 TCP 8083，HTTP 明文 | `/session/*` SDP/ICE 内存交换、`/sessions`、互通页；与 BrowserNode 同进程 |
| WebRTC | UDP 临时端口；可由 `QM_UDP_PORT_MIN/MAX` 限制 | ICE/STUN、DTLS、SRTP/SRTCP、SCTP；不是固定 8080 |
| NATS | 默认 TCP 4222，节点主动外连 | 集群心跳、房间归属、迁移消息；不是媒体链路 |
| QuickRelay | 默认 UDP/TCP 3478；TLS 5349；relay 示例 49152–57000；控制面 9090 | 外部 STUN/TURN 与运维控制面；当前未自动下发给会议浏览器 |
| AI | 示例 HTTP 127.0.0.1:3000 | 配置和请求构造为主，未形成真实媒体旁路 |

`media.port=8080` 是配置基准和健康展示字段，本次没有找到绑定 8080 的媒体 socket。部署时不能只开放 8080，也不能把 HTTP 8081、网关 8083 与 UDP 媒体段混为一谈。完整数据包路径和防火墙清单见架构手册第 2 章。

### 3.2 三套“信令”不能混用

1. `/session/*` 是真正能交换 SDP/candidate 的路径。它按房间寻找“第一个非本人会话”，本质是 1:1 配对桶，不是成员授权和发布订阅系统。
2. `/room/{id}/offer|candidate` 只校验非空、累计计数并返回“已转发”ACK，没有保存或转发给对端；日志中的“信令转发 SDP”不能当作实际分发证据（`crates/qm-signaling/src/lib.rs:579-603`）。
3. `WsRouter` 有 join、offer/answer、candidate 早到队列和广播决策的协议内核，但未找到网络 Upgrade、读写循环和浏览器 `WebSocket` 连接。

此外，`/rooms/*` 使用 `RoomManager`，单数 `/room/*` 使用 `SignalRouter` 内的简化 `State`。浏览器先调用 `/rooms/create`，随后走 `/session/register`，两条路径没有统一参与者身份和准入结果。

### 3.3 媒体实际到哪里去了

`BrowserNode` 创建一个真实 `RTCPeerConnection`，添加预置音视频轨，读取远端 RTP track 和 DataChannel。浏览器与节点可以完成 ICE/DTLS 并收发媒体；但远端音频/视频主要进入接收回调和计数，没有进入 `qm-sfu`，也没有转发给第三个参与者。

这解释了一个常见误解：**“信令服务器不接触媒体”在 SFU 架构中不成立**。信令 HTTP 确实不接触 RTP，但 SFU 媒体节点必须接收并转发 RTP。当前 `/session` 网关不接触 RTP，是因为它只是 SDP/ICE 协调器，真正的 PC 在旁边的 `BrowserNode` 中。

## 四、核心模块深度评价

### 4.1 `qm-common`：配置纪律是优点，但“解析了”不等于“执行了”

优点：

- 配置加载有默认文件、本地覆盖、环境变量和严格字段错误；环境变量按第一个下划线分层，规则明确。
- 内网 CIDR 校验、配置组合校验和日志初始化测试较完整。
- 错误类型与 HTTP 状态映射便于统一处理。

需要注意：

- `auth.enabled`、`auth.tls.enabled` 只是构造校验器/证书配置，HTTP 服务器没有调用它们。
- `media.max_participants`、`media.idle_timeout_secs` 没有传入真实 PC/网关执行；房间人数实际由 `RoomManager` 的房间配置控制。
- `storage.encrypted` 在默认配置中明确写着“后续 Issue 提供”，不能解读为录制加密。
- `cluster.failover_target_secs` 等 SLA 字段没有调度器保证逻辑。

**建议：**为每个配置字段增加“消费者”测试或启动诊断，输出“已生效/未使用”，避免现场产生虚假安全感。

### 4.2 `qm-signaling` 与 `RoomManager`：领域规则不少，身份与事件交付未闭环

`RoomManager` 覆盖创建、密码、等候室、容量、主持人/联席主持、静音、踢人、角色、预约、空房回收和事件序号。对常规业务规则而言，这是项目中较完整的部分。

但生产化有四个关键问题：

1. **身份可自报。** HTTP 请求中的 `peer`、`peer_id`、`host_id` 没有和已验证 JWT 或连接绑定。JWT `verify()` 已存在（`auth.rs:97`），但没有进入路由调用链。
2. **内网判断使用请求 JSON。** `check_peer()` 解析的是客户端提交的 `peer` 字段，不是 TCP `remote_addr`；攻击者可以声明一个内网地址。IceGateway 虽然记录真实 `peer_addr`，但主要用于 mDNS 改写，而不是统一授权。
3. **授权覆盖不一致。** 静音、踢人、销毁等操作有角色检查，但房间查询、预约列表/更新、tick 等管理面不能据此假定已有管理员鉴权。
4. **状态一致性有竞态。** `RoomManager::join` 先在一把锁中做只读计划，再释放锁、重新加锁写入；期间房间可能满员、被销毁或重建（`rooms.rs:987-1100`）。全局 `pending` 事件由 `take_pending_events()` 排空（`rooms.rs:838-840`），一次操作可能取走其他房间/参与者的事件。

**重构方向：**以 `(room_id, room_incarnation, participant_id, connection_epoch)` 为身份主线；校验与写入在同一临界区或使用带版本的原子事务；事件按房间和接收者持久化游标，而不是全局排空。

### 4.3 `qm-media`：真实互通底座可保留，codec 命名需谨慎

值得肯定：

- `SettingEngine`、端口段、NAT 1:1 候选改写、mDNS 处理、m-line candidate 补齐和音视频 pacing，都是围绕真实浏览器问题积累的实现。
- 本机 `cargo test --workspace --features webrtc` 通过 276 个单元测试和 1 个集成测试；其中包含双 PC 和三轨道场景。
- 对“先发包触发 `on_track`，再等待远端 track”的死锁规避，说明作者理解 webrtc-rs 的异步行为。

边界：

- 默认 VP8/H.264/Opus 的部分 codec 实现实际是自定义 RLE/PCM 测试封装，不是标准编码器/解码器，也不能与浏览器真实码流互通。
- `native-codec` 依赖在 Windows 上遇到 `pnacl-build-helper` 的 Unix `mtime()` 编译错误；本次没有验证真实原生编解码。
- `mcu.rs` 生成 xstack/amix 参数，`egress.rs` 生成 FFmpeg 命令，`ai_vision.rs` 做采样和 JSON；它们都没有连接真实 RTP 解码/任务执行。
- 每个 PC 的任务、track 和 session 生命周期还需要统一取消与背压，避免后台任务和远端地址表长期残留。

**结论：**应保留 `BrowserNode`/peer connection 的互通经验，但把“测试 codec”和“生产 codec”明确分包、分特性、分名称。

### 4.4 `qm-sfu`：离线策略模型，不是 RTP 路由器

`TrackRegistry` 和 `SfuRouter` 能表达房间、发布者、轨道、订阅者和离开清理；`recovery.rs`、`simulcast.rs`、`bwe.rs`、`capacity.rs` 也有较清楚的纯函数测试。

然而：

- `qm-sfu/Cargo.toml` 没有 webrtc、Tokio 或网络服务依赖，主程序也没有调用它。
- `Track` 不持有真实 SSRC、PT、MID/RID、transceiver、sender 或 RTP 包。
- NACK cache 保存包描述而不是完整可重传 RTP 包；Router 的 recover 请求还可能新建 cache，无法跨请求保留状态。
- FEC 是教学版 XOR，不是 RFC 5109 ULPFEC 或 RFC 8627 FlexFEC 的线上格式。
- BWE 接收已经计算好的丢包率/延迟梯度，只做简化公式，没有解析 TWCC/RR，也没有控制真实发送码率。
- Simulcast 只有目标层和阈值，没有 RID/SSRC 映射、关键帧等待、层切换连续性和 PLI。
- E2EE 自定义三字节尾标不是 SFrame，也没有密钥分发；浏览器没有形成 Encoded Transform 闭环。
- 硬件加速主要是后端选择，未执行真实 GPU 编解码。

容量模型也存在量级错误：它把 `fps` 直接当作每视频流 RTP PPS，并由 `bitrate/fps` 推平均包长。真实 1080p 帧通常拆成多个 RTP 包，且 P 帧/关键帧大小差异很大。固定 105.6 ms 延迟不随机器、队列和 RTT 变化，所以“200 路达标”只是公式断言。

### 4.5 `qm-cluster`：消息协议齐全，分布式正确性不足

NATS subject、心跳、节点状态、房间状态、路由请求和迁移结果都有定义，适合作为原型协议。但：

- core NATS 是 at-most-once，不保存最后值；启动快照只发一次，不能保证离线节点追回完整状态。
- 各节点本地递增 revision；较小版本被拒绝，**相同 revision 仍覆盖**。没有权威 writer、CAS、source epoch 或 request ID。
- 判死主要依赖本地 `last_seen`，没有租约多数派和 fencing token。网络分区时可能出现双 owner。
- 迁移只向目标节点插入房间归属记录，不迁移成员、密码/等候室、密钥、PC、RTP、订阅和 DataChannel。
- 没有旧 owner 隔离和客户端重连指令，因此不能推出“10 秒无缝迁移”。
- 调度分数主要是房间数/上限和 listener 账面权重，没有真实 CPU、GPU、带宽、PC、PPS 反馈，也没有原子容量预占。
- `CascadeRouter` 根据 RTT 和 visited regions 选下一跳，但没有真实跨节点媒体回源。

**最小可用集群的前置条件：**权威房间存储或单一 owner + CAS 租约、epoch/fencing、完整状态对账、旧节点退位、客户端恢复票据和重连协议。否则建议先明确“单节点；故障后重新入会”，不要承诺高可用迁移。

### 4.6 Web 与客户端：交互展示明显领先于业务闭环

`web/room/index.html` 有完整的会议布局、设备、聊天、成员、白板、AI 和录制入口；`web/interop/index.html` 则提供更真实的 SDP、ICE、codec、RTP 和首帧统计。

需要区分：

- 聊天发送只追加本地消息，未通过 DataChannel/WS 广播。
- 举手、投票、白板、主持操作没有统一的跨端房间事件通道。
- “模拟参会者”和本地检测框可用于演示，但不能作为多人/AI 验收证据。
- 录制主要是浏览器 `MediaRecorder` 本地流，不是服务端录制。
- 字幕、纪要没有音频转写、模型调用和持久化闭环。
- Simulcast/E2EE 控件未全部接入实际 PC 配置。
- Tauri 是 WebView 壳；Flutter/Android/iOS 目录主要是协议示例或片段，不是完整工程，也没有共享 Rust FFI。

**建议：**保留视觉设计，减少“演示模式”和“真实模式”的混淆；所有模拟数据加显式 DEMO 标识，并用统一房间事件协议驱动 UI。

## 五、高并发应该怎样做

### 5.1 先定义并发口径

至少分别测量：

- HTTP/WS 连接数、房间数、每房成员数；
- 发布者数、上行轨道数、simulcast 层数；
- 下行订阅投递数，而不是只看参会人数；
- 音频/视频/屏幕各自码率；
- TURN allocation、relay PPS/Gbps；
- 录制、AI、跨节点回源和旁听扇出。

### 5.2 带宽与 PPS 公式

```text
下行带宽 ≈ Σ 每条订阅投递的实际码率
           + NACK/RTX + FEC + RTCP + 跨节点回源

RTP PPS ≈ Σ 订阅码率(bit/s) / (8 × 平均 RTP 载荷字节数)
```

仅作量级说明：200 条 4 Mbps 流、每条被 4 个接收者订阅，下行约 3.2 Gbps；若平均载荷 1200 字节，约 33.3 万 RTP 包/秒。这不是 QuickMeet 实测，也不代表 200 个参会者。

### 5.3 扩展顺序

1. **真实单机 SFU**：每发布轨道接收循环、每订阅者有界队列、RTCP/NACK、动态订阅、资源清理和指标。
2. **真实压测**：固定 codec、分辨率、码率、包长、订阅矩阵；测 CPU/核、RSS、PPS、Gbps、队列、丢包、首帧、卡顿和 RTT。
3. **房间级 owner 与分片**：一个房间的控制状态有唯一 epoch；媒体尽量同节点，避免每包跨节点。
4. **信令横向扩展**：WS 有界发送、连接级鉴权、限流、事件游标和共享房间存储。
5. **大房间/旁听分发**：active speaker、simulcast、每边缘节点一份回源、listener 扇出树；不要让每个旁听者订阅所有视频。
6. **QuickRelay 独立扩容**：互斥 relay 段、容量指标、ready/draining、强制 relay 验收。
7. **最后做跨地域级联**：区域权威、回源鉴权、骨干带宽、环路防护、关键帧恢复和区域故障演练。

一个慢订阅者不能阻塞发布者 read loop 或整个房间。背压、降层、丢帧、音频优先和断开策略必须在真实媒体队列中实现。

## 六、QuickRelay 的正确协作方式

QuickRelay 负责 STUN/TURN，不负责房间权限、订阅或 SRTP 解密。推荐链路：

1. 用户经 HTTPS/WSS 完成身份和房间准入。
2. QuickMeet 拉取 QuickRelay `/readyz`、`/metrics`，过滤 draining/满载节点。
3. QuickMeet 用共享 secret 签发短期 TURN 凭证，通过受保护的入会响应返回 `iceServers`。
4. 浏览器执行 Allocate、CreatePermission、ChannelBind 和 ICE checks。
5. 客户端到 relay 可以是 TURN/ChannelData；relay 到 QuickMeet 是 relay 端口池发出的 peer UDP；DTLS-SRTP 仍然端到端保护媒体。

当前 `select_best_nodes` 和 `issue_ephemeral_turn_cred` 只是纯函数；没有 HTTP 指标采集、入会响应下发，`BrowserNode::new` 也使用空 ICE servers。

本次查看 QuickRelay 上游 `main` 时还发现：配置模式下 TCP/TLS accept 任务主要 peek/记录 TLS，未看到完整 TURN 数据处理接线。这可能只是该快照状态，不等于所有 release。若现场依赖 `3478/TCP` 或 `turns:5349`，必须固定版本并实测 Allocate、ChannelData、Refresh 和真实媒体中继；不能只检查端口监听。

## 七、安全与交付优先级

### P0：先修安全和真实主链

- 将 JWT/会话身份接入所有 HTTP/WS/session 路径；使用 socket remote address，禁止信任自报 IP。
- 统一 `/rooms`、`/room`、`/session` 的参与者和房间模型；每个操作校验房间、角色、成员状态和连接代际。
- 限制 HTTP body、SDP、candidate 数组、注册频率和会话数量；生产强制 HTTPS/WSS 或可信 TLS 代理。
- 实现真实多人发布/订阅，或接入成熟 SFU；至少用三个真实浏览器完成音视频、屏幕、聊天、管控、离开和重连。
- 修复 RoomManager join 原子性、事件隔离和资源回收。
- 修正 Compose：NATS 主机名与 IP 校验冲突、8081 重复宿主映射、未启用的 8222 健康端点、集群模式不监听 8081、UDP/EIP/端口段以及镜像默认未启用 webrtc。

### P1：让规模和故障可验证

- 每订阅者队列、RTCP/NACK、基本 simulcast、关键帧请求、pacing 和浏览器 getStats。
- 真实 QuickRelay 选择、临时凭证、强制 relay 与长会 refresh 测试。
- 权威房间存储/CAS、owner epoch、fencing、快照对账、客户端恢复。
- NATS 断连、重复/乱序消息、节点杀进程、网络分区、NATS 重启和滚动升级演练。
- 真实负载矩阵与长期稳定性测试。

### P2：再扩展 AI、录制、MCU、SIP、跨区

这些能力都应建立在可复用的媒体旁路和任务系统上：真实轨道订阅/解码、任务队列、存储、重试、权限、审计、资源限额和回放。否则每增加一个按钮，只会增加新的演示状态。

## 八、自研还是采用成熟 SFU

如果目标是尽快形成可私有化交付的会议产品，建议认真评估 **LiveKit、mediasoup、Janus/Jitsi Videobridge 等成熟 SFU**：

- 它们已经处理真实 RTP/RTCP、订阅 renegotiation、拥塞控制、simulcast、重连和大量浏览器兼容问题。
- QuickMeet 可以保留自己的房间权限、内网管控、审计、预约、AI 和 Web 产品层，通过明确的控制接口与 SFU 连接。
- 代价是引入新的运行时/部署组件和控制面映射，需要评估许可证、离线交付、Rust 团队维护成本和故障边界。

如果目标是坚持 Rust/webrtc-rs 自研，则应缩小承诺：先做少量房间、明确人数、真实 SFU、单节点可靠运行。现有 `qm-sfu` 模型可以保留为策略和测试基础，但必须接受“媒体内核与弱网工程是一项长期工作”，不能用模型测试替代线上验收。

## 九、本次实际验证

| 命令/检查 | 结果 |
|---|---|
| `cargo test --workspace` | 通过：266 个单元测试；QuickRelay 集成测试 0 个 |
| `cargo test --workspace --features webrtc` | 通过：276 个单元测试 + 1 个 STUN URL/双 PC 测试；含真实双 PC 和三轨道测试 |
| `cargo test --workspace --all-features` | Windows 失败：`pnacl-build-helper 1.4.11` 使用 Unix `Metadata::mtime()`，未进入 QuickMeet 自身测试；失败与 native-codec/opus 依赖相关 |
| 手册离线 Chrome 检查 | 16 个章节锚点、12 张图、21 张表；图片全部加载，无控制台错误、无外部请求，桌面无横向页面溢出 |

特别澄清：名为 `quickmeet_webrtc_pair_with_quickrelay_stun` 的测试只读取 `QM_TEST_STUN_URL` 并放入 ICE 配置，然后验证两个 webrtc-rs PC 连接；它没有启动 QuickRelay，也没有断言 srflx/relay candidate，不能作为真实 QuickRelay/TURN 验收。

## 十、最终评价

QuickMeet 的代码并非“没有东西”，而是**有价值的零件尚未组成承诺中的系统**。房间规则、配置校验、WebRTC 兼容经验和大量纯函数测试，都是下一阶段可以利用的资产。

最重要的架构转变应当是：

> 从“为每个规划能力增加一个模型、页面和测试”，转向“让身份、房间、信令、PC、RTP、订阅和故障恢复形成一条可观测、可压测、可追责的真实链路”。

做到这一点后，QuickMeet 的私有化、内网合规和 AI 产品层才有可靠的承载基础；在此之前，不建议对外承诺多人规模、弱网指标、无感迁移、万人跨区或完整 AI 会议闭环。
