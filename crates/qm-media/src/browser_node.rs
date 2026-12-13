//! 浏览器互通用的 SFU 侧节点（验收标准 2 的端到端部分）。
//!
//! 链路：浏览器（`getUserMedia` / `getDisplayMedia`，本端真实编解码）
//!   → ICE 网关 `POST /session/*`（SDP/ICE 互换）
//!   → 本模块的 webrtc-rs `RTCPeerConnection`（SFU 侧，同样真实编解码）
//!   → 收包数、协商结果、data channel 全部可观测。
//!
//! 媒体只在浏览器与本机 SFU 之间走 ICE 直连（host candidate，无 STUN/TURN），
//! 网关从不接触媒体字节 —— 私有化部署硬约束（无公网上报）。
//!
//! 本模块的 [`BrowserNode`] 是纯 webrtc-rs 对象装配，不涉及 HTTP；HTTP 侧的接入
//! 在 `qm-signaling::ice_gateway`（负责把 SDP/candidate 文本搬过来）。
//!
//! 编译开关：`cargo test -p qm-media --features webrtc`。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use qm_common::error::{Error, Result};
use webrtc::api::media_engine::{MIME_TYPE_OPUS, MIME_TYPE_VP8};
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp::packet::Packet;
use webrtc::track::track_local::track_local_static_rtp::TrackLocalStaticRTP;
use webrtc::track::track_local::{TrackLocal, TrackLocalWriter};

use super::{
    attach_handlers, default_api, webrtc_version, CandidateBox, PeerConnectionReport,
    StreamConfig, TrackPayloadCb,
};

/// 一个 SFU 侧会话端点：与一个浏览器 tab 一一对应。
#[derive(Clone)]
pub struct BrowserNode {
    /// 会话 ID（由 ICE 网关 `/session/register` 分配）。
    pub sid: String,
    /// SFU 侧 PeerConnection。
    pub pc: Arc<RTCPeerConnection>,
    /// SFU 侧发送轨道（RTP 原样透传，Hub 转发层把其他节点的完整 RTP 包
    /// `write_rtp` 进来；浏览器收到的就是对端发来的原始 RTP，含 header 的
    /// `timestamp`/`sequence_number`/`marker`，解码器才能重组出完整帧）。
    pub writers: Vec<Arc<TrackLocalStaticRTP>>,
    /// 收到的远端媒体轨道数。
    pub tracks: Arc<AtomicU32>,
    /// 收到的远端 RTP 包数（媒体往返的计量点）。
    pub packets: Arc<parking_lot::Mutex<u32>>,
    /// 协商到的 codec 描述（`MIME/clock-rate`）。
    pub codecs: Arc<parking_lot::Mutex<Vec<String>>>,
    /// SFU 侧写出的样本数（每个 writer 每次 `write_sample` 计一次）。
    pub frames_sent: Arc<AtomicU32>,
    /// SFU 侧收到的远端 ICE candidate 数（供报告统计）。
    pub remote_candidates: Arc<AtomicU32>,
    /// 本端（SFU）自己的 ICE candidate —— 由 `attach_handlers` 收集。
    pub ice_candidates: CandidateBox,
    /// 收到的 data channel（offer 端主动建，answer 端在这里收到）。
    pub data_channel: Arc<parking_lot::Mutex<Option<Arc<RTCDataChannel>>>>,
    /// SFU 侧收到的 data channel 消息。
    pub data_messages: Arc<parking_lot::Mutex<Vec<webrtc::data_channel::data_channel_message::DataChannelMessage>>>,
}

impl BrowserNode {
    /// 用一组流配置建出 SFU 端点并挂好回调（不发起任何网络动作）。
    ///
    /// `ice_servers`：STUN/TURN 服务器列表。传空切片时 PeerConnection 只用 host
    /// candidate（无 STUN/TURN）；传 QuickRelay 的 STUN URL 后，SFU 也能拿到
    /// srflx candidate（云服务器 NAT 后必须走反射候选）。
    ///
    /// `payload_cb`：可选的远端 track payload 回调。Hub 转发层会传它；1:1 互通不传
    /// （默认 None，此时 `attach_handlers` 里 on_track 只计数不吐 payload）。
    pub async fn new(
        sid: String,
        streams: &[StreamConfig],
        ice_servers: Vec<RTCIceServer>,
        payload_cb: Option<TrackPayloadCb>,
    ) -> Result<Self> {
        // ICE mDNS 模式保留 webrtc-rs 默认（`QueryOnly`），但要注意：**不要
        // 指望它把浏览器的 `.local` 候选解析成真实 IP** —— 那一条路径在
        // webrtc-ice 0.17.2 上是断的。
        //
        // `agent_internal.rs::find_remote_candidate` 的匹配条件是
        // `c.address() == ip.to_string() && c.port() == port`，而 `address()` 只
        // 读 `self.address`；`set_ip()` 收到 mDNS 应答后只改 `network_type` 与
        // `resolved_addr`，**从不更新 `address`**。所以远端候选的 `address` 永远是
        // `<uuid>.local`，跟 STUN success 的真实 IP 永远对不上 → 日志里出现
        // `discard success message from (…), no such remote`，ICE 停在 Checking。
        //
        // 因此网关侧（`qm_signaling::ice_gateway`）会把两端的 `.local` 候选都
        // 改写成字面 IP 再入库，`add_remote_candidate_init` 拿到的已经是真 IP。
        // 这里不能用 `Disabled`——它不报错，而是静默丢掉整个候选。详见仓库根的
        // `_mdns_diag.md`。
        let api = default_api();
        let pc = Arc::new(
            api.new_peer_connection(super::rtc_configuration_with_ice(ice_servers, false))
                .await
                .map_err(|e| Error::WebRtc(format!("SFU 侧 PeerConnection 创建失败：{e}")))?,
        );

        let mut writers = Vec::new();
        for sc in streams {
            let (id, stream_id) = sc.track_identifiers();
            let track = Arc::new(TrackLocalStaticRTP::new(
                sc.capability.clone(),
                id,
                stream_id,
            ));
            let as_local: Arc<dyn TrackLocal + Send + Sync> = track.clone();
            pc.add_track(as_local).await.map_err(|e| {
                Error::WebRtc(format!("SFU 侧 add_track 失败：{e}"))
            })?;
            writers.push(track);
        }

        let node = Self {
            sid,
            pc,
            writers,
            tracks: Arc::new(AtomicU32::new(0)),
            packets: Arc::new(parking_lot::Mutex::new(0)),
            codecs: Arc::new(parking_lot::Mutex::new(Vec::new())),
            frames_sent: Arc::new(AtomicU32::new(0)),
            remote_candidates: Arc::new(AtomicU32::new(0)),
            ice_candidates: Arc::new(parking_lot::Mutex::new(Vec::new())),
            data_channel: Arc::new(parking_lot::Mutex::new(None)),
            data_messages: Arc::new(parking_lot::Mutex::new(Vec::new())),
        };
        // 浏览器（offerer）主动建 data channel，SFU 这里只接收。
        attach_handlers(
            node.pc.clone(),
            node.tracks.clone(),
            node.packets.clone(),
            node.codecs.clone(),
            node.ice_candidates.clone(),
            node.data_channel.clone(),
            node.data_messages.clone(),
            payload_cb,
        );
        Ok(node)
    }

    /// 收浏览器的 offer，回本端的 answer（SDP 文本）。
    pub async fn apply_offer(&self, offer_sdp: &str) -> Result<String> {
        let offer = sdp_from_text(offer_sdp, "offer")?;
        self.pc
            .set_remote_description(offer)
            .await
            .map_err(|e| Error::WebRtc(format!("set_remote_description 失败：{e}")))?;
        let answer = self
            .pc
            .create_answer(None)
            .await
            .map_err(|e| Error::WebRtc(format!("create_answer 失败：{e}")))?;
        self.pc
            .set_local_description(answer)
            .await
            .map_err(|e| Error::WebRtc(format!("set_local_description 失败：{e}")))?;
        self.local_sdp().await.ok_or_else(|| {
            Error::WebRtc("answer 端 localDescription 为空".to_string())
        })
    }

    /// 本端（SFU）自己的 ICE candidate —— 取走即清空，交给网关让浏览器补齐。
    ///
    /// `candidate` 字段是 SDP 原文（`candidate:...`），浏览器 `onicecandidate`
    /// 收到的也是同一格式，两端对称。
    /// 取走（清空）本会话未投递的 ICE candidate。
    ///
    /// 返回的是**完整的 `RTCIceCandidateInit` JSON**，不是 `candidate` 原文：
    /// 浏览器的 `pc.addIceCandidate()` 要求同时给 `sdpMid` 和 `sdpMLineIndex`
    /// （WebRTC 规范），只给 `candidate` 字符串会报
    /// `Candidate missing values for both sdpMid and sdpMLineIndex`。
    /// webrtc-rs 的 `onicecandidate` 回调把这三个字段都填齐了，这里原样
    /// 序列化出去，两端字段完全对齐。
    pub fn drain_ice_candidates(&self) -> Vec<RTCIceCandidateInit> {
        let mut out = Vec::new();
        {
            let mut guard = self.ice_candidates.lock();
            out.append(&mut guard);
        }
        out.into_iter()
            .filter(|c| !c.candidate.trim().is_empty())
            .collect()
    }

    /// 收对端发来的 ICE candidate（完整 init JSON：含 `sdpMid` / `sdpMLineIndex`），
    /// 交给 webrtc-rs 并计数。
    ///
    /// 浏览器 `onicecandidate` 给的就是完整 JSON，网关原样转发；直接解析
    /// 成 `RTCIceCandidateInit` 比只拿 `candidate` 文本更严格——WebRTC 规范
    /// 要求 `sdpMid` 与 `sdpMLineIndex` 成对出现。
    pub async fn add_remote_candidate_init(&self, init: &serde_json::Value) -> Result<()> {
        self.remote_candidates.fetch_add(1, Ordering::Relaxed);
        let init_obj: RTCIceCandidateInit = serde_json::from_value(init.clone())
            .map_err(|e| Error::WebRtc(format!("candidate init JSON 解析失败：{e}")))?;
        if init_obj.sdp_mid.is_none() || init_obj.sdp_mline_index.is_none() {
            tracing::warn!(
                cand = %init,
                "对端 candidate 缺 sdpMid / sdpMLineIndex（浏览器会拒绝应用）"
            );
        }
        self.pc
            .add_ice_candidate(init_obj)
            .await
            .map_err(|e| Error::WebRtc(format!("add_ice_candidate 失败：{e}")))
    }

    /// 当前 answer 的 SDP 文本（没有则为 `None`）。
    pub async fn local_sdp(&self) -> Option<String> {
        self.pc.local_description().await.map(|d| d.sdp)
    }

    /// 用确定性合成帧喂每条轨道（SFU 的回发流），返回写出的样本数。
    ///
    /// 注意：本方法会把**同一份** `stream` 帧写到**所有** writer 上，语义是
    /// "这一批帧广播到所有轨道"。浏览器互通场景下每条轨道内容不同（视频/音频），
    /// 必须用 [`Self::push_frame_to_writer`] 按索引定向写入；否则音频 writer
    /// 会收到视频字节、视频 writer 收到音频字节，浏览器两个轨都解不出帧。
    pub async fn push_frames(&self, frames: u32, stream: &StreamConfig) -> Result<u32> {
        let mut sent = 0u32;
        for w in &self.writers {
            for _ in 0..frames {
                w.write_rtp(&make_sample_packet(stream)?)
                    .await
                    .map_err(|e| Error::WebRtc(format!("write_rtp 失败：{e}")))?;
                sent += 1;
            }
        }
        self.frames_sent.fetch_add(sent, Ordering::Relaxed);
        Ok(sent)
    }

    /// 只把 `stream` 的帧写到第 `writer_index` 条轨道。
    ///
    /// `writers` 与建节点时的 `streams` 按序一一对应（见 [`Self::new`]），
    /// 所以这里可以直接按索引取。这是浏览器互通会话的正确喂法：
    /// 视频帧只进视频 writer，Opus 帧只进音频 writer。
    pub async fn push_frame_to_writer(
        &self,
        writer_index: usize,
        frames: u32,
        stream: &StreamConfig,
    ) -> Result<u32> {
        let Some(w) = self.writers.get(writer_index) else {
            return Err(Error::WebRtc(format!(
                "writer_index {writer_index} 越界（共 {} 条轨道）",
                self.writers.len()
            )));
        };
        let mut sent = 0u32;
        for _ in 0..frames {
            w.write_rtp(&make_sample_packet(stream)?)
                .await
                .map_err(|e| Error::WebRtc(format!("write_rtp 失败：{e}")))?;
            sent += 1;
        }
        self.frames_sent.fetch_add(sent, Ordering::Relaxed);
        Ok(sent)
    }

    /// 只把一份**指定字节**的帧写到第 `writer_index` 条轨道。
    ///
    /// 循环回喂码流资产用：`stream` 只提供轨道语义（时长、是否为视频），
    /// 实际载荷由调用方按帧序号从资产里取——同一个 `StreamConfig` 的
    /// `frame_bytes` 永远是首帧，直接复用会一直在重发第一帧。
    pub async fn push_bytes_to_writer(
        &self,
        writer_index: usize,
        _stream: &StreamConfig,
        data: Vec<u8>,
    ) -> Result<u32> {
        let Some(w) = self.writers.get(writer_index) else {
            return Err(Error::WebRtc(format!(
                "writer_index {writer_index} 越界（共 {} 条轨道）",
                self.writers.len()
            )));
        };
        let pkt = Packet {
            payload: data.into(),
            ..Default::default()
        };
        w.write_rtp(&pkt)
            .await
            .map_err(|e| Error::WebRtc(format!("write_rtp 失败：{e}")))?;
        self.frames_sent.fetch_add(1, Ordering::Relaxed);
        Ok(1)
    }

    /// 生成一份互通报告（验收报告数据源，字段全部可断言）。
    pub fn report(&self) -> PeerConnectionReport {
        let mut codecs = self.codecs.lock().clone();
        codecs.sort();
        codecs.dedup();
        PeerConnectionReport {
            state: self.pc.connection_state().to_string(),
            state_peer: "n/a（对端为浏览器）".to_string(),
            frames_sent: self.frames_sent.load(Ordering::Relaxed),
            media_tracks_received: self.tracks.load(Ordering::Relaxed),
            rtp_packets_received: *self.packets.lock(),
            data_channels_open: u32::from(self.data_channel.lock().is_some()),
            data_channel_messages: self.data_messages.lock().len() as u32,
            ice_candidates_exchanged: self.remote_candidates.load(Ordering::Relaxed),
            negotiated_codecs: codecs,
            webrtc_rs_version: webrtc_version(),
        }
    }

    /// 会话拆除（幂等）。
    pub async fn close(&self) {
        let _ = self.pc.close().await;
    }
}

/// 把一份**合成帧字节**包成 RTP 包（`push_frames` / `push_frame_to_writer` 用）。
///
/// RTP 头里的 `timestamp` 按 `stream.duration` 递增推，让浏览器解码器拿到
/// 单调递增的时间轴——否则所有帧 timestamp 相同，解码器会把它们当成
/// 同一帧的重复包直接丢弃（`framesDecoded` 永远 0）。`sequence_number`
/// 用一个进程级计数器递增，保证多轨道之间也不冲突。
static SAMPLE_SEQ: AtomicU32 = AtomicU32::new(1);

fn make_sample_packet(stream: &StreamConfig) -> Result<Packet> {
    let clock = stream.capability.clock_rate.max(1);
    // 帧时长对应的采样点增量（如 90000Hz / 33ms ≈ 2700）。
    let dur = stream.duration.max(Duration::from_millis(1)).as_micros();
    let ts_step = ((dur as u64 * clock as u64) / 1_000_000).clamp(1, u32::MAX as u64) as u32;
    // 用 seq 反推 timestamp，保证单调递增且与帧间隔成比例。
    let seq = SAMPLE_SEQ.fetch_add(1, Ordering::Relaxed) as u16;
    let ts = SAMPLE_SEQ.load(Ordering::Relaxed).saturating_mul(ts_step);
    Ok(Packet {
        header: webrtc::rtp::header::Header {
            sequence_number: seq,
            timestamp: ts,
            ..Default::default()
        },
        payload: stream.frame_bytes.clone().into(),
    })
}

/// 把网关收到的 SDP 文本包成 webrtc-rs 描述。
pub fn sdp_from_text(sdp: &str, kind: &str) -> Result<RTCSessionDescription> {
    let desc = match kind {
        "offer" => RTCSessionDescription::offer(sdp.to_string()),
        "answer" => RTCSessionDescription::answer(sdp.to_string()),
        other => return Err(Error::WebRtc(format!("未知 SDP 类型：{other}"))),
    };
    desc.map_err(|e| Error::WebRtc(e.to_string()))
}

/// 把网关收到的 ICE candidate 文本包成 webrtc-rs init。
pub fn ice_init_from_text(candidate: &str) -> RTCIceCandidateInit {
    RTCIceCandidateInit {
        candidate: candidate.to_string(),
        sdp_mid: None,
        sdp_mline_index: None,
        username_fragment: None,
    }
}

/// 断言"音频始终是 Opus"（验收标准 4 的运行时侧校验）。
pub fn has_opus_audio(codecs: &[String]) -> bool {
    codecs.iter().any(|c| c.starts_with("audio/opus"))
}

/// 断言视频协商结果落在 VP8 / H.264 之一（降级后的结果也必须是这两者）。
pub fn video_codec_is_supported(codecs: &[String]) -> Option<String> {
    codecs
        .iter()
        .find(|c| c.starts_with("video/VP8") || c.starts_with("video/H264"))
        .cloned()
}

/// 浏览器端应该请求的 codec 能力摘要（给前端日志与报告用）。
pub fn browser_expected_codecs() -> Vec<String> {
    vec![
        format!("{MIME_TYPE_VP8}/90000"),
        "video/H264/90000".to_string(),
        format!("{MIME_TYPE_OPUS}/48000/2"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SDP 解析失败要明确报错（网关不应吞掉畸形 SDP）。
    #[test]
    fn malformed_sdp_is_reported() {
        assert!(sdp_from_text("this is not sdp", "offer").is_err());
        assert!(sdp_from_text("v=0", "unknown-kind").is_err());
    }

    /// ICE candidate init 只填 candidate 字段（其余交给 webrtc-rs 解析）。
    #[test]
    fn ice_init_carries_only_the_candidate_text() {
        let init = ice_init_from_text("candidate:1 1 udp 2130706431 127.0.0.1 9 typ host");
        assert_eq!(init.sdp_mid, None);
        assert_eq!(init.sdp_mline_index, None);
        assert!(init.candidate.contains("udp"));
    }

    /// codec 断言：音频必须 Opus，视频只认 VP8 / H.264。
    #[test]
    fn codec_assertions_match_the_negotiation_rules() {
        assert!(has_opus_audio(&["audio/opus/48000".to_string()]));
        assert!(!has_opus_audio(&["video/VP8/90000".to_string()]));
        assert_eq!(
            video_codec_is_supported(&[
                "audio/opus/48000".to_string(),
                "video/VP8/90000".to_string(),
            ]),
            Some("video/VP8/90000".to_string())
        );
        assert_eq!(video_codec_is_supported(&["audio/opus/48000".to_string()]), None);
        assert_eq!(browser_expected_codecs().len(), 3, "VP8 / H.264 / Opus 三条");
    }
}
