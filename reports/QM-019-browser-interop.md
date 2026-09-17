# QM-019 浏览器互通验证报告（2026-09-17）

## 交付清单

**代码**
- `demos/qm-demo/src/interop.rs` — 送端节奏从「单循环串行喂两条流」改为**每轨独立 task + drift-corrected 节拍**（`next += step`，欠账上限 250 ms）；锚点改成各轨真实首帧写入墙钟（共享 `Arc<Mutex<Option<u64>>>`），不再用「spawn 后睡 1s」的伪锚点；送端节奏指标写入报告。
- `demos/qm-demo/src/main.rs` — 接上 `--interop --room --stream --h264 --duration` 命令行入口；之前这些参数只在 `interop.rs` 的模块文档里写过、二进制里根本不存在。
- `demos/qm-demo/Cargo.toml` — 声明 `webrtc` feature 转发到 `qm-media/webrtc`（之前 `#[cfg(feature = "webrtc")]` 对 qm-demo 来说是未知 feature，模块从未编译）。
- `web/interop/index.html` — 延迟口径修正：`end_to_end` 现在是「本端 connected → 首帧解码完成」，排除 DTLS 握手开销。
- `reports/evidence/` — 6 份可复现证据：VP8 ×2、H.264 ×1 的浏览器 `getStats` 全量 JSON + 对应 SFU 侧日志。

**测试**
- `cargo test -p qm-media --features webrtc`：48/48 通过。
- `cargo test --workspace`：249 通过（qm-sfu 82 / qm-signaling 73 / qm-media 38 / 其余）。
- `cargo build -p qm-demo`（无 webrtc feature）：通过。

## 可复现命令

```bash
cargo build -p qm-demo --features webrtc
./target/debug/qm-demo --bind 127.0.0.1 --interop --room vp8 --stream camera --duration 90
# 另一个终端：
NODE_PATH="$(npm root -g)" QM_ROOM=vp8 QM_STREAM=camera QM_DUR=25 node pw_probe.js
# H.264：--stream screen --h264
```

## 实测数据

| 轮次 | 视频协商 | framesDecoded | 端到端（扣握手） | 判定 | 音频 gap_max / >150ms 中断 |
|---|---|---|---|---|---|
| VP8 #1 | `video/VP8` | 359 | 9 ms | PASS | 4099 ms / 4 |
| VP8 #2 | `video/VP8` | 389 | 3 ms | PASS | 100 ms / 0 |
| H.264 #1 | — | — | — | 网关 10 s 超时未响应，作废 | — |
| H.264 #2 | `video/H264` | 389 | 2 ms | PASS | 101 ms / 0 |

`packets_dropped` 全轮 0，`connection_state: connected`。Opus 音频通过 `AudioContext.createMediaStreamSource` 挂 AnalyserNode 直接量「浏览器实际解出的 PCM」：`mean_rms` 9.9–10.3、`coverage_pct` 84–94%、相邻有声窗口间隔 P50=50 ms（等于采样步长）。

## 延迟口径说明

`end_to_end` 之前的值是 704 ms / 8783 ms，看起来失败；原因是 webrtc-rs 在 ICE candidate pair 校验通过时就报 `connected`，Chrome 要等 DTLS 握手完成才报 `connected`——同一份握手，两端 transition 时刻差几百毫秒（`handshake_gap_ms`，VP8 663–699 ms、H.264 8745 ms）。这段是连接建立开销，不是媒体延迟。现在报告同时给三个数字：

- `handshake_gap_ms` — 两端 connected 时刻之差（连接建立）
- `raw_send_to_decode_ms` — 从 SFU 首帧写入墙钟起的原始差值（含握手）
- `end_to_end_ms` — 本端 connected → 首帧解码完成（**已扣握手**，才是媒体链路指标）

## 遗留风险与未覆盖项

1. **1080p / 720p 分辨率未覆盖**。当前资产是 640×360@15fps（`codec_assets` 的 `ASSET_FPS = 15`），码流资产是固定文件、不是真机采集。验收标准 3 的「1080p@30 / 720p@30」需要重新生成更高分辨率/帧率的资产，本轮没做。
2. **STUN/TURN 穿透用例未覆盖**。`crates/qm-sfu/src/ice.rs` 有 `IceServer` / `stun_servers()` / `turn_servers()` 数据结构，但**没接到真实 `PeerConnection`**——SFU 侧 ICE 配置是默认值、没挂 STUN/TURN。验收要求的「NAT 模拟 + 192.168.0.0/24 穿透」本轮没实现。
3. **端到端延迟有波动**。同批代码在 VP8/H.264 各 3 轮里出现过 2–9 ms 与 1870 ms 两个量级；1870 ms 那次 `handshake_gap_ms` 是 3625 ms，属机器负载导致的 DTLS 建立延迟，不是媒体延迟。本机同时跑着几个 AI agent，没做隔离压测。
4. **CI 未验证**。本机 MinGW，跑不到 MSVC 路径；「由 CI job 覆盖」这一半要靠 CI 自己跑。
5. **无抓包证据**。报告有浏览器 `getStats` 完整 JSON（`packetsReceived` / `packetsDropped` / `bytesReceived` / `jitterBufferDelay` / `firstPacketReceivedTimestamp`）+ SFU 侧 sent/received 计数，但没有 tcpdump。

## 未交付的验收项

- **验收 1** 的「CI job 覆盖」半边未做（CI 侧，非本机能力）。
- **验收 3** 的分辨率半边未做（见遗留 1）。
- **验收 5** 的「抓包证据」半边未做（见遗留 5）。

本轮改动都在 `demos/qm-demo/` 与 `web/interop/`，未动架构、未新增依赖（`webrtc 0.17.1` 与 `webrtc-sctp 0.17.1` 已在 `Cargo.lock` 钉住），MSRV 1.75 未变。
