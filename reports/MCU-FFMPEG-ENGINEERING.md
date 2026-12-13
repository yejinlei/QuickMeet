## MCU 真实 ffmpeg 混流通路已接入并通过端到端验证

MCU 已从「只有参数模板」变成**真实可运行的混流链路**，服务器 120.48.95.95 上完成部署与双 tab 浏览器端到端验证。

### 链路形态

```
浏览器 A/B 的 VP8 RTP ──(UDP 端口)──▶ ffmpeg `-f rtp -i in.sdp`
  ──(解码 → xstack=inputs=2 合成 → libvpx 重编码)──▶ `-f rtp rtp://127.0.0.1:16500`
Rust UdpSocket 读回合成 RTP ──(Packet::unmarshal)──▶ write_rtp 给所有订阅者
```

`--mcu` 模式下视频包**不再透传**，只喂给 ffmpeg；引擎输出的单路合成流才是浏览器收到的唯一视频轨。

### 端到端验证结果（真实数据）

| 指标 | 单参与者 | 2 参与者 |
|---|---|---|
| ffmpeg 输入 | `[0:v]copy[vout]`（直通） | `xstack=inputs=2:layout=0_0\|w0_0` |
| `out_frames` | 784+ | **2160 且持续增长**（引擎持续产帧） |
| 浏览器解码 | dec=213 fps=15 | **Tab A dec=595 fps=15 / Tab B dec=557 fps=15** |
| 合成流交付 | — | delivered_bytes 3.1MB → 4.47MB 持续增长 |
| 视频轨数 | 1（合成） | 1（合成，无重复透传） |
| `remoteTracks` | 2（1 视频+1 音频） | 2（单条合成视频+音频） |

2 路 xstack 合成 → 单路输出 → 双方各 15fps 解码，**且只有一条合成视频轨**，三个验收点全部达成。

### 修复的三个根因

1. **`-analyzeduration/-probesize` 吃掉关键帧**。ffmpeg `-f rtp` 探测期拉长会把关键帧当探测样本消费，读循环再无 `Keyframe missing` 可用 → 输出 0 帧。已删除该参数。

2. **slot 集合只按 count 判断、不按哪几个 slot**。参与者先落 slot 0/1 被淘汰后新参与者落 2/3，count 相同但端口错位（ffmpeg 监听 16004/16006，feed 发 16000/16002），永不重建。已改为 `active_signature` bitmask 精确判断。

3. **探测期闸门缺失（2 路 xstack 不产帧的根因）**。ffmpeg `-f rtp` 要在探测期收到**关键帧**才能解出流宽高（`Could not find codec parameters ... unspecified size`），该结论在探测期结束不可逆；xstack 拿不到尺寸 → `Error initializing filters` → 合成永久停摆。单输入 `[0:v]copy` 不需要尺寸能出帧，掩盖了此问题。已加 `vp8_is_keyframe`（VP8 payload 首字节 bit0 = P 位）闸门：探测期内每个 slot 只放行第一个关键帧、丢弃增量帧，保证 ffmpeg 在每个输入上看到的第一个包必是关键帧。

配合：`interop.rs` 报表 task 检测到 `out_frames` 未增长时每 2s 反复发 PLI（不只重建时发一次），确保 ffmpeg 探测期有新鲜关键帧流入；`ensure_engine` spawn 失败时清零状态强制下次重试（否则 `count==cur` 提前返回永不重建）。

### 改动文件

- `crates/qm-media/src/mcu_engine.rs`：`active_signature` bitmask、探测期关键帧闸门（`vp8_is_keyframe` + `keyframe_seen`）、spawn 失败状态重置
- `demos/qm-demo/src/hub.rs`：`request_keyframes()`（PLI 请求关键帧）
- `demos/qm-demo/src/interop.rs`：未产帧持续 PLI 的报表 task

### 待用户确认的资源问题

Multica server（192.168.0.77:8080）当前不可达，daemon 心跳失败、`multica` CLI 无输出，本条评论无法通过平台投递。上述内容即为完整交付。