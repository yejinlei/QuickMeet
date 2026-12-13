//! QuickMeet 多人 SFU Hub（1:N / N:N 媒体转发层）。
//!
//! 设计：Hub 维护所有 BrowserNode 列表，每个 BrowserNode 的远端 track
//! **完整 RTP 包**（含 header + payload，已 SRTP 解密）通过 TrackPayloadCb
//! 吐出来（同步 channel.send，不阻塞 read loop），Hub 独立 task 从 channel
//! 消费 → 遍历所有其他节点 → 用 `TrackLocalStaticRTP::write_rtp` **原样透传**
//! 完整 RTP 包到目标节点的同 codec writer（video/VP8 -> idx 0, audio/opus -> idx 1）。
//!
//! 为什么透传完整 RTP 包而不是 payload：RTP 头里的 `timestamp` /
//! `sequence_number` / `marker` 是浏览器解码器重组帧的必需信息。若只传
//! payload 再用 `TrackLocalStaticSample` 重建，会把**每个 RTP 包当成一帧**，
//! 浏览器收得到包（`framesReceived > 0`）却永远解不出画面
//! （`framesDecoded == 0`）。
//!
//! MCU 模式（`mcu: Some(McuEngineConfig)`）：视频包**不再透传**，只喂给
//! ffmpeg 合成器；引擎输出单路合成 RTP，`write_rtp` 到**所有**订阅者的
//! 视频 writer（即唯一一条视频轨，含来源）。音频仍走透传路径。
//!
//! MVP 限制：所有 BrowserNode 协商到同一套 codec（目前默认 VP8+Opus），
//! 不做转码、不做 SVC 分层、同一浏览器的 payload 不回发。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use qm_media::mcu_engine::{McuEngine, McuEngineConfig};
use qm_media::peer_connection::browser_node::BrowserNode;
use qm_media::peer_connection::TrackPayloadCb;
use webrtc::rtp::packet::Packet;
use webrtc::track::track_local::track_local_static_rtp::TrackLocalStaticRTP;
use webrtc::track::track_local::TrackLocalWriter;

/// Hub 收到的一条 payload 消息（从 BrowserNode 的 on_track read loop 吐出来）。
struct DispatchMsg {
    /// payload 来源 BrowserNode 的 sid（不转发给自己）。
    source_sid: String,
    /// 完整 RTP 包（含 header + payload，已 SRTP 解密）。
    packet: Packet,
    /// codec mime，如 `"video/VP8"`、`"audio/opus"`。
    mime: String,
}

/// Hub 对外暴露的 active node entry。
#[derive(Clone)]
pub struct NodeEntry {
    pub sid: String,
    pub node: Arc<BrowserNode>,
}

/// 多人 SFU Hub。
pub struct Hub {
    /// 所有已注册 BrowserNode 的列表。
    nodes: Arc<parking_lot::Mutex<Vec<NodeEntry>>>,
    /// payload 分发 channel（非阻塞，read loop 同步写）。
    dispatch_tx: flume::Sender<DispatchMsg>,
    /// 可选 MCU 引擎（Some = MCU 模式，视频走 ffmpeg 合成）。
    mcu: Option<Arc<McuEngine>>,
    /// MCU 合成流已交付的字节数（`write_rtp` 返回 `Ok(n)` 且 `n>0` 才计）。
    /// 注意 `write_rtp` 在轨道无 binding 时返回 `Ok(0)` 而非 `Err`——
    /// 只用 `is_ok()` 判断会把「没绑定、0 字节交付」误判成「已转发」。
    mcu_delivered: Arc<std::sync::atomic::AtomicU64>,
    /// MCU 合成流已交付的包数（`write_rtp` 返回成功即计，含 `Ok(0)`）。
    mcu_packets: Arc<std::sync::atomic::AtomicU64>,
    /// Hub dispatch 收到的视频 payload 数（含 SFU 透传与 MCU 喂入）。
    video_payloads: Arc<std::sync::atomic::AtomicU64>,
    /// MCU 模式下 `slot_for` 返回 None（无空闲 slot）的次数（观测）。
    mcu_no_slot: Arc<std::sync::atomic::AtomicU64>,
    /// MCU 模式下 `feed_video` 返回 false（发送失败）的次数（观测）。
    mcu_feed_fail: Arc<std::sync::atomic::AtomicU64>,
}

impl Hub {
    pub fn new() -> Self {
        Self::with_mcu(None)
    }

    /// 带可选 MCU 引擎的 Hub。`mcu_cfg = Some(_)` 时启动 ffmpeg 合成器，
    /// 视频包只喂进引擎、不做透传；引擎输出的合成单路由 Hub 自己消费的 task
    /// `write_rtp` 到所有节点的视频 writer（视频轨仅此一条合成流）。
    /// 音频仍走透传路径。
    ///
    /// 启动失败（ffmpeg 缺失、端口占用）时自动降级为纯 Hub 转发，不阻塞会话。
    pub fn with_mcu(mcu_cfg: Option<McuEngineConfig>) -> Self {
        let (tx, rx) = flume::unbounded::<DispatchMsg>();
        let nodes: Arc<parking_lot::Mutex<Vec<NodeEntry>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));
        let mcu_delivered: Arc<std::sync::atomic::AtomicU64> =
            Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mcu_packets: Arc<std::sync::atomic::AtomicU64> =
            Arc::new(std::sync::atomic::AtomicU64::new(0));
        let video_payloads: Arc<std::sync::atomic::AtomicU64> =
            Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mcu_no_slot: Arc<std::sync::atomic::AtomicU64> =
            Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mcu_feed_fail: Arc<std::sync::atomic::AtomicU64> =
            Arc::new(std::sync::atomic::AtomicU64::new(0));

        // 先建引擎，拿到输出 channel。
        let (mcu, mcu_out) = match mcu_cfg {
            Some(cfg) => match McuEngine::start(cfg) {
                Ok((eng, rx_out)) => {
                    tracing::info!("MCU 引擎已启动（ffmpeg 混流模式）");
                    (Some(eng), Some(rx_out))
                }
                Err(e) => {
                    tracing::warn!(err = %e, "MCU 引擎启动失败，降级为纯 Hub 转发");
                    (None, None)
                }
            },
            None => (None, None),
        };

        // 分发 task：消费 channel + 喂 MCU。
        let nodes_dispatch = nodes.clone();
        let mcu_for_task = mcu.clone();
        let vp_for_task = video_payloads.clone();
        let no_slot_for_task = mcu_no_slot.clone();
        let feed_fail_for_task = mcu_feed_fail.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv_async().await {
                    Ok(msg) => {
                        // MCU 模式：视频包只喂给引擎，**不做 SFU 透传**。
                        // 合成单路由下面的输出 task 写进同一个视频 writer
                        // （writers[0]），若同时透传原生视频，两条流的
                        // sequence_number / timestamp 会在该轨道上交错，
                        // 浏览器解不出画面（`framesDecoded` 停在 0）。
                        // 音频仍走 `dispatch_one` 透传。
                        if let Some(mcu) = &mcu_for_task {
                            if msg.mime.starts_with("video/") {
                                vp_for_task.fetch_add(1, Ordering::Relaxed);
                                match mcu.slot_for(&msg.source_sid) {
                                    Some(idx) => {
                                        if !mcu.feed_video(idx, &msg.packet) {
                                            feed_fail_for_task.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                    None => {
                                        no_slot_for_task.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                                continue;
                            }
                        }
                        dispatch_one(&nodes_dispatch, msg);
                    }
                    Err(_) => break, // channel 关闭
                }
            }
        });

        // MCU 输出消费 task：合成 RTP 包 write_rtp 给所有节点的音频 writer。
        // 视频 writer 的 mime 是 video/VP8，合成流也是 video/VP8，
        // 所以写到 idx 0（视频 writer）即可；音频仍走透传。
        if let Some(rx_out) = mcu_out {
            let nodes_out = nodes.clone();
            let delivered = mcu_delivered.clone();
            let packets = mcu_packets.clone();
            tokio::spawn(async move {
                while let Ok(pkt) = rx_out.recv_async().await {
                    let n = write_mcu_packet(&nodes_out, pkt).await;
                    delivered.fetch_add(n, Ordering::Relaxed);
                    packets.fetch_add(1, Ordering::Relaxed);
                }
            });
        }

        Self {
            nodes,
            dispatch_tx: tx,
            mcu,
            mcu_delivered,
            mcu_packets,
            video_payloads,
            mcu_no_slot,
            mcu_feed_fail,
        }
    }

    /// Hub dispatch 收到的视频 payload 数（0 = 浏览器视频包从未到达 Hub）。
    pub fn video_payload_count(&self) -> u64 {
        self.video_payloads.load(Ordering::Relaxed)
    }

    /// MCU 模式下 `slot_for` 无空闲 slot 的次数。
    pub fn mcu_no_slot_count(&self) -> u64 {
        self.mcu_no_slot.load(Ordering::Relaxed)
    }

    /// MCU 模式下 `feed_video` 发送失败次数。
    pub fn mcu_feed_fail_count(&self) -> u64 {
        self.mcu_feed_fail.load(Ordering::Relaxed)
    }

    /// MCU 合成流已交付的字节数（0 = 引擎没出帧，或视频轨道无 binding）。
    pub fn mcu_delivered_bytes(&self) -> u64 {
        self.mcu_delivered.load(Ordering::Relaxed)
    }

    /// MCU 合成流已交付的包数（与字节数一起用于区分 `Ok(0)`）。
    pub fn mcu_delivered_packets(&self) -> u64 {
        self.mcu_packets.load(Ordering::Relaxed)
    }

    /// 当前 Hub 是否运行在 MCU 模式。
    pub fn mcu_enabled(&self) -> bool {
        self.mcu.is_some()
    }

    /// 取 MCU 引擎句柄（None = 非 MCU 模式），供上层打周期统计。
    pub fn mcu_engine(&self) -> Option<Arc<McuEngine>> {
        self.mcu.clone()
    }

    /// 向所有已注册节点请求**视频关键帧**（发送 RTCP PLI）。
    ///
    /// 在 MCU 模式下，ffmpeg 重建后需要**新鲜关键帧**才能产帧：现有参与者只
    /// 发增量帧（浏览器仅在轨道开始时发一次关键帧，之后只在收到 PLI/FIR 时
    /// 才再发）。若 ffmpeg 探测窗口内等不到关键帧，会报 `Keyframe missing` +
    /// `Connection timed out` → 输出 0 帧。上层周期报表 task 检测到
    /// `eng.rebuild_count()` 变化时调用本方法，让每个浏览器回一个关键帧，
    /// ffmpeg 立即有数据可解码。
    ///
    /// 实现：遍历 `pc.get_receivers()`，找到 video receiver，取其 track 的
    /// SSRC 作 `media_ssrc`，构造 `PictureLossIndication` 并 `write_rtcp`。
    /// 找不到 video receiver 时跳过（该节点可能还在协商中，等下一轮）。
    pub fn request_keyframes(&self) {
        for entry in self.nodes.lock().iter() {
            let pc = entry.node.pc.clone();
            let sid = entry.sid.clone();
            // write_rtcp 是 async；这里在 tokio task 里发，避免阻塞调用方。
            tokio::spawn(async move {
                let receivers = pc.get_receivers().await;
                for recv in receivers {
                    let tracks = recv.tracks().await;
                    // 找第一个 video track（codec MIME 前缀判类型）。
                    let media_ssrc = tracks
                        .iter()
                        .find(|t| t.codec().capability.mime_type.starts_with("video/"))
                        .map(|t| t.ssrc());
                    if let Some(ssrc) = media_ssrc {
                        let pli = webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication {
                            sender_ssrc: 0,
                            media_ssrc: ssrc,
                        };
                        let pkt: Box<dyn webrtc::rtcp::packet::Packet + Send + Sync> = Box::new(pli);
                        match pc.write_rtcp(&[pkt]).await {
                            Ok(n) => {
                                if n > 0 {
                                    tracing::debug!(sid = %sid, ssrc, "MCU 已向浏览器请求视频关键帧（PLI）");
                                }
                            }
                            Err(e) => {
                                tracing::warn!(sid = %sid, err = %e, "MCU 请求视频关键帧（PLI）失败");
                            }
                        }
                        break; // 一个 video receiver 就够
                    }
                }
            });
        }
    }

    /// 注册一个新 BrowserNode。
    pub fn register(&self, sid: String, node: Arc<BrowserNode>) {
        self.nodes.lock().push(NodeEntry { sid, node });
    }

    /// 当前 Hub 里有几个 BrowserNode。
    pub fn len(&self) -> usize {
        self.nodes.lock().len()
    }

    /// 当前 Hub 里所有已注册 BrowserNode 的克隆快照（供最终报告用）。
    pub fn nodes(&self) -> Vec<NodeEntry> {
        self.nodes.lock().clone()
    }

    /// 构造一个可选的 TrackPayloadCb，订阅 sid 对应 BrowserNode 的远端 track。
    ///
    /// 返回的闭包是**同步**的（read loop 里 spawn 的 payload_cb 不能 await），
    /// 它只做一件事：把 payload 塞进 flume channel（unbounded，非阻塞）。
    /// 真正的分发逻辑在 Hub 自己起的 tokio task 里跑。
    pub fn make_payload_cb(&self, sid: String) -> TrackPayloadCb {
        let tx = self.dispatch_tx.clone();
        Arc::new(move |packet: &Packet, mime: &str| {
            let msg = DispatchMsg {
                source_sid: sid.clone(),
                packet: packet.clone(),
                mime: mime.to_owned(),
            };
            let _ = tx.send(msg); // unbounded 不会阻塞
        })
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

/// 把一条 payload 分发给 Hub 里所有**其他**节点的同 codec writer。
fn dispatch_one(nodes: &parking_lot::Mutex<Vec<NodeEntry>>, msg: DispatchMsg) {
    let writer_idx = match msg.mime.as_str() {
        m if m.starts_with("video/") => 0usize,
        m if m.starts_with("audio/") => 1usize,
        _ => return,
    };

    // 收集 (目标节点, 同 codec RTP writer)。保留节点引用是为了在写入成功后
    // 递增它的 `frames_sent` 计数——Hub 路径绕过了
    // `BrowserNode::push_bytes_to_writer`，若不在这里计数，`stats_line` 会
    // 永远显示 `frames_sent=0`，被误判成「转发没发生」。
    let targets: Vec<(Arc<BrowserNode>, Arc<TrackLocalStaticRTP>)> = {
        let g = nodes.lock();
        g.iter()
            .filter(|e| e.sid != msg.source_sid)
            .filter_map(|e| {
                e.node
                    .writers
                    .get(writer_idx)
                    .cloned()
                    .map(|w| (e.node.clone(), w))
            })
            .collect()
    };

    if targets.is_empty() {
        return;
    }

    for (node, writer) in targets {
        let w = writer.clone();
        let node = node.clone();
        let pkt = msg.packet.clone();
        tokio::spawn(async move {
            // 原样透传完整 RTP 包：`write_rtp` 保留 header 的
            // `timestamp` / `sequence_number` / `marker`，浏览器解码器才能把
            // 分散的 RTP 包重组回完整 VP8/H.264 帧（`framesDecoded > 0`）。
            // 用 `TrackLocalStaticSample` 重建会把每个 RTP 包当一帧，
            // 浏览器收得到包却永远解不出画面。
            if w.write_rtp(&pkt).await.is_ok() {
                node.frames_sent.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
}

/// MCU 合成输出：把 ffmpeg 合成好的单路 RTP 包 write_rtp 给**所有**节点的视频 writer。
///
/// 与 `dispatch_one` 不同，这里**不排除来源**——合成流是所有人的叠加，
/// 每个订阅者都应收到。音频仍走透传（`dispatch_one`），只有视频被合成流覆盖。
async fn write_mcu_packet(nodes: &parking_lot::Mutex<Vec<NodeEntry>>, pkt: Packet) -> u64 {
    let targets: Vec<(Arc<BrowserNode>, Arc<TrackLocalStaticRTP>)> = {
        let g = nodes.lock();
        g.iter()
            .filter_map(|e| {
                // 视频 writer（idx 0）。
                e.node
                    .writers
                    .first()
                    .cloned()
                    .map(|w| (e.node.clone(), w))
            })
            .collect()
    };

    if targets.is_empty() {
        return 0;
    }

    let mut bytes = 0u64;
    for (node, writer) in targets {
        // `write_rtp` 返回 `Ok(n)`，n 是实际写入的字节数。轨道无 binding
        // 时返回 `Ok(0)`（不是 Err）——若只判 `is_ok()`，会把「没绑定、
        // 0 字节交付」误判成「已转发」，`frames_sent` 涨但浏览器没收到。
        if let Ok(n) = writer.write_rtp(&pkt).await {
            if n > 0 {
                node.frames_sent.fetch_add(1, Ordering::Relaxed);
                bytes += n as u64;
            }
        }
    }
    bytes
}
