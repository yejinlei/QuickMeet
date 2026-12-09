# QuickMeet

基于 **Rust (`webrtc-rs 0.17.1`)** 的私有化极速 WebRTC 视频会议系统，与 [QuickRelay](https://github.com/yejinlei/QuickRelay) 深度配套。

* **项目主页**：https://yejinlei.github.io/QuickMeet/
* **在线测试 Demo**：https://yejinlei.github.io/QuickMeet/demo.html
* **用户手册**：https://yejinlei.github.io/QuickMeet/user-manual.html
* **架构手册**：https://yejinlei.github.io/QuickMeet/architecture-manual.html

## 核心特性与实测指标

* **SFU 媒体引擎**：支持 VP8 / H.264 / Opus、NACK/FEC 弱网恢复、**Simulcast（360p/720p/1080p）+ Dynacast**（0 订阅自动停推）、**GCC/TWCC 拥塞控制带宽估计**、**E2EE 密文透传**。
* **分布式集群与跨区级联**：基于 core NATS 的房间状态同步、心跳判死与 10s 故障迁移，支持跨地域 SFU 级联路由（`qm-cluster::cascade`）。
* **QuickRelay 多实例穿透联动**：`qm-common` 内置 `[ice]` 配置，`qm-media` 支持 STUN/TURN 注入，`qm-signaling::ice_dispatch` 自动挑选最低负载 QuickRelay 实例并签发 Ephemeral 临时凭证。
* **服务端录制与本地 AI 纪要**：内置 `ffmpeg` 录制流水线与本地硅基流动 AI 会议纪要接口（严格内网合规）。
* **开箱即用前端**：提供轻量 ES Module SDK（`web/sdk/quickmeet-sdk.js`，含自动 ICE Restart）与完整会议室 UI（`web/room/index.html`）。
* **全量验证**：**251+ 项回归测试全绿**；Chrome VP8/H.264/Opus 端到端扣握手延迟 2–9 ms（0 丢包）；与 QuickRelay 实测 `webrtc-rs` 双端建连 0.44 s 通过。

## 快速开始

```bash
cargo build --release
cargo test --workspace
QM_NETWORK_BIND_HOST=127.0.0.1 ./target/release/qm-demo --signal --bind 127.0.0.1
```

3 节点 NATS 集群部署：
```bash
docker-compose up -d --build
```
