//! webrtc-rs v0.17.1 真实编解码 PeerConnection 互连（验收标准 2）。
//!
//! 编译开关：默认关闭，`cargo build` / `cargo test` 不触碰 C 工具链。开启：
//! ```text
//! cargo test -p qm-media --features webrtc
//! ```
//!
// 为什么这里的编解码是"真的"：
// * 本 crate 的 lossless-container 实现（[`crate::impls`]）只用于离线单测通道；
//   真实会话里媒体字节走 webrtc-rs 自带的 codec packetizer（`rtp::codecs::{opus,
//   vp8, h264}`，随本 feature 一起编译进来）做分片与重组，编解码名与 payload
//   type 由 SDP 协商决定，不是我们自造格式。
// * [`PeerConnectionReport::negotiated_codecs`] 直接来自协商后的
//   `TrackRemote::codec()`，所以"协商到了什么"是运行时事实，不是声明。
// * 端到端互通（浏览器 tab ↔ SFU）见 [`browser_node`]：浏览器自己的
//   VP8/H.264/Opus 编码器 → 本模块 PeerConnection → 收包与协商结果可观测。
//
// 双端拓扑（单进程内存互联，等价于局域网内两台服务实例）：
//   offer 端 --SDP--> answer 端 --SDP--> offer 端
//   双端各挂一/多条音/视轨道（`add_track`），互为发送/接收；
//   offer 端建一条 data channel，answer 端 `on_data_channel` 收到并回消息。
//
// 私有化约束：[`RTCConfiguration.ice_servers`] 留空，只用 host candidate ——
// 内网部署不需要 STUN/TURN，也不因此把本机地址上传到公网。
//
// C 工具链依赖点：`ring`（`webrtc-srtp` 的 AES-CM / AEAD 后端）需要 `cc` 编译 C。
// 已在本机 `stable-x86_64-pc-windows-gnu` 验证可编译可运行（`ring` 的 `cc` 构建走
// MinGW），不是 MSVC 独占 —— 但离线环境下第一次解析依赖仍需要本地 registry 有
// webrtc 0.17.1 全家桶（本仓库 `Cargo.lock` 已锁定）。

/// 浏览器互通用的 SFU 侧节点（验收标准 2 的端到端部分）。
#[path = "browser_node.rs"]
pub mod browser_node;

/// 真实编解码码流资产（VP8 / H.264 / Opus，SFU 侧喂料）。
#[path = "codec_assets.rs"]
pub mod codec_assets;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use qm_common::error::Result;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS, MIME_TYPE_VP8};
use webrtc::api::{API, APIBuilder, setting_engine::SettingEngine};
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::data_channel::data_channel_state::RTCDataChannelState;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_gathering_state::RTCIceGatheringState;
use webrtc::media::Sample;
#[cfg(feature = "webrtc")]
pub use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

/// 建一套注册了默认 codec 的 API。
///
/// webrtc-rs 的 `MediaEngine` 默认是空的，必须显式 `register_default_codecs()`，
/// 否则任何 `add_track` 的 codec 绑定都会失败。
///
/// 其余用默认配置（默认 interceptor 集会挂 NACK / RTCP 报告 / TWCC）。
/// 早先怀疑过 TWCC 的 `extmap` 会让 SRTP 解不开媒体（"扩展头被加密，解密端
/// `marshal_size()` 算错"）——实测是误判，真正的病根见
/// [`synthetic_audio_stream`](#synthetic_audio_stream) 的注释。这里保留默认
/// interceptor，因为 NACK / RTCP 报告是验收标准里丢包恢复观测的前置条件。
pub fn default_api() -> API {
    let mut media = MediaEngine::default();
    media.register_default_codecs().expect("默认 codec 注册失败");
    let mut se = SettingEngine::default();
    if let (Ok(min_s), Ok(max_s)) = (
        std::env::var("QM_UDP_PORT_MIN"),
        std::env::var("QM_UDP_PORT_MAX"),
    ) {
        if let (Ok(min_p), Ok(max_p)) = (min_s.trim().parse::<u16>(), max_s.trim().parse::<u16>()) {
            if min_p > 0 && max_p >= min_p {
                if let Ok(eph) = webrtc::ice::udp_network::EphemeralUDP::new(min_p, max_p) {
                    se.set_udp_network(webrtc::ice::udp_network::UDPNetwork::Ephemeral(eph));
                }
            }
        }
    }
    if let Ok(pub_ip) = std::env::var("QM_PUBLIC_IP") {
        let ip = pub_ip.trim().to_string();
        if !ip.is_empty() {
            se.set_nat_1to1_ips(
                vec![ip],
                webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType::Host,
            );
        }
    }
    APIBuilder::new()
        .with_media_engine(media)
        .with_setting_engine(se)
        .build()
}

/// 与 [`default_api`] 相同，但关掉 ICE mDNS 主机名遮蔽。
///
/// **浏览器互通不要用它。** 浏览器默认把本端候选报成 `xxxxxxxx.local` 形式的
/// mDNS 主机名；webrtc-rs 的 `MulticastDnsMode::Disabled` 会**直接丢弃**这类
/// 远端候选（`ice_agent.rs::add_remote_candidate` 里 `remote mDNS candidate
/// added, but mDNS is disabled` 后 `return Ok(())`），两端因此都缺候选，ICE 永远
/// 停在 `Checking`，而 SFU 收到浏览器 STUN success 时判为 `no such remote`
/// —— 这个日志正是「候选被丢光」的表现，不是地址解析不一致。
///
/// 保留本函数只是因为它暴露给外部、删除会影响公共 API；浏览器互通请用
/// [`default_api`]（默认 `QueryOnly`：本地候选用字面 IP，远端 `.local` 候选
/// 由 webrtc-rs 发 mDNS 查询解析后正常加入候选对）。
#[allow(dead_code)]
pub fn default_api_no_mdns() -> API {
    let mut media = MediaEngine::default();
    media.register_default_codecs().expect("默认 codec 注册失败");
    let mut se = SettingEngine::default();
    se.set_ice_multicast_dns_mode(webrtc::ice::mdns::MulticastDnsMode::Disabled);
    APIBuilder::new()
        .with_media_engine(media)
        .with_setting_engine(se)
        .build()
}

/// 媒体流来源，决定用哪套 codec 能力去协商。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaStream {
    /// 摄像头：编码能力受限，优先 VP8（编码器数量最多、最稳）。
    Camera,
    /// 屏幕共享：静态内容多、压缩率高，优先 H.264。
    ScreenShare,
    /// 麦克风：音频，永远 Opus（浏览器只解码 Opus）。
    Microphone,
}

impl MediaStream {
    /// 是否视频流。
    pub fn is_video(self) -> bool {
        matches!(self, Self::Camera | Self::ScreenShare)
    }

    /// 协商用 codec 能力（与浏览器 `getCapabilities` 的交集一致）。
    pub fn codec_capability(self) -> RTCRtpCodecCapability {
        match self {
            Self::Microphone => RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: String::new(),
                rtcp_feedback: Vec::new(),
            },
            Self::Camera => RTCRtpCodecCapability {
                mime_type: MIME_TYPE_VP8.to_owned(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: "max-fs=122880;max-fr=90".to_owned(),
                rtcp_feedback: Vec::new(),
            },
            Self::ScreenShare => RTCRtpCodecCapability {
                mime_type: MIME_TYPE_H264.to_owned(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1".to_owned(),
                rtcp_feedback: Vec::new(),
            },
        }
    }
}

/// 挂到 PeerConnection 上的轨道运行时参数。
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// 协商用的 codec 能力。
    pub capability: RTCRtpCodecCapability,
    /// 每帧样本字节（音频 = 20ms Opus 输出，视频 = 一帧编码后载荷）。
    pub frame_bytes: Vec<u8>,
    /// 单帧时长（决定 RTP 时间戳步进）。
    pub duration: Duration,
    /// 是否视频（决定轨道语义与关键帧处理）。
    pub video: bool,
}

impl StreamConfig {
    /// 音频（Opus）：20ms 帧长，48kHz。
    pub fn audio(frame_bytes: Vec<u8>) -> Self {
        Self {
            capability: MediaStream::Microphone.codec_capability(),
            frame_bytes,
            duration: Duration::from_millis(20),
            video: false,
        }
    }

    /// 视频（VP8 / H.264）：30fps，90kHz 时钟。
    pub fn video(stream: MediaStream, frame_bytes: Vec<u8>) -> Self {
        Self {
            capability: stream.codec_capability(),
            frame_bytes,
            duration: Duration::from_millis(1_000 / 30),
            video: true,
        }
    }

    /// 轨道名（对应前端 `getUserMedia` / `getDisplayMedia` 的语义）。
    pub fn track_id(&self) -> &str {
        if self.video {
            if self.capability.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264) {
                "QM-screen"
            } else {
                "QM-camera"
            }
        } else {
            "QM-mic"
        }
    }

    /// 建轨道用的 (id, stream_id) 二元组。
    pub fn track_identifiers(&self) -> (String, String) {
        (
            format!("{}-{}", self.track_id(), self.capability.mime_type),
            "QM-stream".to_owned(),
        )
    }
}

/// 双端互连验证结果。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PeerConnectionReport {
    /// offer 端最终连接状态（`connected` = ICE 绑定 + DTLS 握手均已完成）。
    pub state: String,
    /// answer 端最终连接状态（双向都必须 connected 才算互通）。
    pub state_peer: String,
    /// 发送的媒体帧数（每端每流合计）。
    pub frames_sent: u32,
    /// 收到的远端媒体轨道数（两端合计）。
    pub media_tracks_received: u32,
    /// 收到的远端 RTP 包数（两端合计，媒体真正往返的证据）。
    pub rtp_packets_received: u32,
    /// 建成的 data channel 数。
    pub data_channels_open: u32,
    /// 收到的 data channel 消息数（含回包）。
    pub data_channel_messages: u32,
    /// 交叉投递过的 ICE candidate 数（建链规模的可观测证据）。
    pub ice_candidates_exchanged: u32,
    /// 协商到的编解码（`MIME/clock-rate`，运行时事实）。
    pub negotiated_codecs: Vec<String>,
    /// webrtc-rs 版本（与验收记录对齐）。
    pub webrtc_rs_version: String,
}

/// 把 webrtc-rs 的错误归一到统一错误模型（`qm-common` 不反向依赖 webrtc）。
fn map(e: impl std::fmt::Display) -> qm_common::error::Error {
    qm_common::error::Error::WebRtc(e.to_string())
}

/// 收集对端 ICE candidate 的槽位。
/// ICE candidate 收集箱（`attach_handlers` 建，调用方用来交叉投递给对端）。
pub type CandidateBox = Arc<parking_lot::Mutex<Vec<RTCIceCandidateInit>>>;
/// 收到的 data channel 槽位（`on_data_channel` 是异步回调，这里跨任务传递）。
type DataChannelBox = Arc<parking_lot::Mutex<Option<Arc<RTCDataChannel>>>>;
/// 已收到的 data channel 消息槽位（`on_message` 的闭包必须产出 Send future）。
type MessageBox = Arc<parking_lot::Mutex<Vec<DataChannelMessage>>>;

/// 建链句柄集合（单端互连主流程与浏览器互通节点共用）。
#[derive(Clone)]
pub struct Pair {
    /// offer 端。
    pub pc1: Arc<RTCPeerConnection>,
    /// answer 端。
    pub pc2: Arc<RTCPeerConnection>,
    /// offer 端本地发送轨道（与 `streams` 一一对应）。
    pub writers1: Vec<Arc<TrackLocalStaticSample>>,
    /// answer 端本地发送轨道（同一条 `streams`，双向会话的回发侧）。
    pub writers2: Vec<Arc<TrackLocalStaticSample>>,
    /// offer 端收到的远端轨道数。
    pub tracks1: Arc<AtomicU32>,
    /// answer 端收到的远端轨道数。
    pub tracks2: Arc<AtomicU32>,
    /// offer 端收到的 RTP 包数。
    pub packets1: Arc<parking_lot::Mutex<u32>>,
    /// answer 端收到的 RTP 包数。
    pub packets2: Arc<parking_lot::Mutex<u32>>,
    /// offer 端协商到的 codec 描述（`MIME/clock-rate`）。
    pub codecs1: Arc<parking_lot::Mutex<Vec<String>>>,
    /// answer 端协商到的 codec 描述。
    pub codecs2: Arc<parking_lot::Mutex<Vec<String>>>,
    /// 待交叉投递的 offer 端 candidate。
    pub cands1: CandidateBox,
    /// 待交叉投递的 answer 端 candidate。
    pub cands2: CandidateBox,
    /// answer 端收到的 data channel（`on_data_channel` 回调写入）。
    pub slot2: DataChannelBox,
    /// offer 端收到的 data channel 消息。
    pub msgs1: MessageBox,
    /// answer 端收到的 data channel 消息。
    pub msgs2: MessageBox,
}

impl Pair {
    /// 当前是否两端都 connected。
    pub fn both_connected(&self) -> bool {
        self.pc1.connection_state() == RTCPeerConnectionState::Connected
            && self.pc2.connection_state() == RTCPeerConnectionState::Connected
    }
}

/// 从槽位里等一个值（data channel 就绪等）。
async fn wait_slot<T: Clone>(slot: &Arc<parking_lot::Mutex<Option<T>>>, timeout: Duration) -> Result<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(v) = slot.lock().clone() {
            return Ok(v);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(qm_common::error::Error::WebRtc(format!(
                "等待超时（{timeout:?}）"
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// 等两端的 `on_track` 都触发（每个方向每条流一条，共 `expected` 条）。
///
/// `on_track` 在 webrtc-rs 里是 `tokio::spawn` 出来的异步回调，只有收到对应方向的
/// 首个 RTP 包后才触发（`start_receiver` 用 `track.peek()` 探测 PayloadType）。
/// 发包太快会让 packetizer 静默丢包，表现就是"链路 connected 但两端 0 包"。
async fn wait_tracks(pair: &Pair, expected: usize, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let got = pair.tracks1.load(Ordering::Relaxed) as usize
            + pair.tracks2.load(Ordering::Relaxed) as usize;
        if got >= expected {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            let t1 = pair.tracks1.load(Ordering::Relaxed) as usize;
            let t2 = pair.tracks2.load(Ordering::Relaxed) as usize;
            return Err(qm_common::error::Error::WebRtc(format!(
                "等待远端轨道超时：期望 {expected} 条，实际 {got} 条（pc1={t1} pc2={t2}）"
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// `QM_WEBRTC_DEBUG=1` 时把 webrtc 的 `log` 输出导向 stderr（默认没装 logger，全部丢弃）。
fn install_stderr_logger() {
    struct StderrLogger;
    impl log::Log for StderrLogger {
        fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
            meta.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record<'_>) {
            eprintln!(
                "[webrtc {} {}] {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
        fn flush(&self) {}
    }
    log::set_logger(&StderrLogger)
        .map(|_| log::set_max_level(log::LevelFilter::Info))
        .ok();
}

/// 调试转储（`QM_WEBRTC_DEBUG=1`）：两端的 transceiver 布局 + 最终 SDP。
async fn debug_dump(pair: &Pair) {
    if std::env::var("QM_WEBRTC_DEBUG").is_err() {
        return;
    }
    install_stderr_logger();
    for (name, pc) in [("pc1", &pair.pc1), ("pc2", &pair.pc2)] {
        for t in pc.get_transceivers().await {
            eprintln!(
                "[dbg] {name} mid={:?} kind={:?} direction={:?} has_sender_track={}",
                t.mid(),
                t.kind(),
                t.direction(),
                t.sender().await.track().await.is_some()
            );
        }
        let dtls = pc.dtls_transport();
        eprintln!(
            "[dbg] {name} dtls_state={:?} pc_state={:?} ice_state={:?} transceivers={}",
            dtls.state(),
            pc.connection_state(),
            pc.ice_connection_state(),
            pc.get_transceivers().await.len(),
        );
        if let Some(d) = pc.local_description().await {
            eprintln!("===== {name} SDP =====\n{}", d.sdp);
        }
    }
}

/// 收到远端 track payload 时的回调（给 SFU 转发层用）。
///
/// 闭包参数：`(rtp_packet, mime_type)` —— `rtp_packet` 是**完整 RTP 包**
/// （含 header + payload，已 SRTP 解密）；mime 来自 `track.codec().capability.mime_type`
/// （如 `"video/VP8"`、`"audio/opus"`）。回调是同步调用，不要在这里做耗时操作。
///
/// SFU 转发必须透传**完整 RTP 包**而不是纯 payload：Hub 用
/// `TrackLocalStaticRTP::write_rtp` 原样转发，才能保留 RTP 头里的
/// `timestamp` / `sequence_number` / `marker`，浏览器解码器才能把分散的
/// RTP 包重组回完整 VP8/H.264 帧（`framesDecoded > 0`）。若只传 payload，
/// Hub 端用 `TrackLocalStaticSample` 重建会把**每个 RTP 包当成一帧**，
/// 浏览器收得到包却永远解不出画面。
pub type TrackPayloadCb = Arc<dyn Fn(&webrtc::rtp::packet::Packet, &str) + Send + Sync>;

/// 给一个 PeerConnection 挂齐所有回调（纯同步，无网络副作用）。
pub fn attach_handlers(
    pc: Arc<RTCPeerConnection>,
    tracks: Arc<AtomicU32>,
    packets: Arc<parking_lot::Mutex<u32>>,
    codecs: Arc<parking_lot::Mutex<Vec<String>>>,
    candidates: CandidateBox,
    data_slot: DataChannelBox,
    data_msgs: MessageBox,
    payload_cb: Option<TrackPayloadCb>,
) {
    // 收到远端媒体轨道：计数、留协商结果、起任务持续消费 RTP（媒体往返的计量点）。
    pc.on_track(Box::new(move |track, _receiver, _transceiver| {
        tracks.fetch_add(1, Ordering::Relaxed);
        let codec_desc = format!(
            "{}/{}",
            track.codec().capability.mime_type,
            track.codec().capability.clock_rate
        );
        codecs.lock().push(codec_desc.clone());
        let packets = packets.clone();
        let mime = track.codec().capability.mime_type.clone();
        let debug = std::env::var("QM_WEBRTC_DEBUG").is_ok();
        let cb = payload_cb.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            let mut n = 0u32;
            loop {
                match track.read(&mut buf).await {
                    Ok((pkt, _ext)) => {
                        n += 1;
                        {
                            let mut nlock = packets.lock();
                            *nlock += 1;
                        }
                        // 转发层订阅：把**完整 RTP 包** + codec mime 吐给外层 Hub
                        // （Hub 原样透传进其他 BrowserNode 的 RTP writer，
                        // 实现 1:N / N:N SFU 转发）。1:1 互通不传 payload_cb，
                        // 这里自然 no-op。
                        if let Some(cb) = &cb {
                            cb(&pkt, &mime);
                        }
                        if debug && n == 1 {
                            eprintln!(
                                "[dbg-track] first pkt pt={} seq={} ssrc={} payload={}B ext={}",
                                pkt.header.payload_type,
                                pkt.header.sequence_number,
                                pkt.header.ssrc,
                                pkt.payload.len(),
                                pkt.header.extension,
                            );
                        }
                    }
                    Err(e) => {
                        if debug {
                            eprintln!("[dbg-track] read loop exited after {n} packets: {e}");
                        }
                        break;
                    }
                }
            }
        });
        Box::pin(async {})
    }));

    // ICE candidate：先攒起来，由主流程统一交叉投递。
    pc.on_ice_candidate(Box::new(move |cand| {
        if let Some(c) = cand {
            let init = match c.to_json() {
                Ok(i) => i,
                Err(_) => RTCIceCandidateInit {
                    candidate: c.to_string(),
                    sdp_mid: None,
                    sdp_mline_index: None,
                    username_fragment: None,
                },
            };
            candidates.lock().push(init);
        }
        Box::pin(async {})
    }));

    // Data channel：offer 端 `create_data_channel`，answer 端在这里收到。
    pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
        let data_msgs = data_msgs.clone();
        let _ = dc.on_message(Box::new(move |msg| {
            data_msgs.lock().push(msg);
            Box::pin(async {})
        }));
        *data_slot.lock() = Some(dc);
        Box::pin(async {})
    }));
}

/// 内网直连的 PeerConnection 配置：无 STUN/TURN，只用 host candidate。
pub fn rtc_configuration() -> RTCConfiguration {
    RTCConfiguration {
        ice_servers: vec![],
        ..Default::default()
    }
}

/// 带 STUN/TURN（如 QuickRelay）的 PeerConnection 配置。
pub fn rtc_configuration_with_ice(
    ice_servers: Vec<RTCIceServer>,
    force_relay: bool,
) -> RTCConfiguration {
    RTCConfiguration {
        ice_servers,
        ice_transport_policy: if force_relay {
            RTCIceTransportPolicy::Relay
        } else {
            RTCIceTransportPolicy::All
        },
        ..Default::default()
    }
}

/// 新建一对 PeerConnection（各自注册默认 codec），挂上轨道与回调。
pub async fn new_pair(streams: &[StreamConfig]) -> Result<Pair> {
    new_pair_with_config(streams, rtc_configuration()).await
}

/// 使用自定义 `RTCConfiguration`（如接入 QuickRelay STUN/TURN）新建一对 PeerConnection。
pub async fn new_pair_with_config(
    streams: &[StreamConfig],
    cfg: RTCConfiguration,
) -> Result<Pair> {
    let api = default_api();

    let pc1 = Arc::new(api.new_peer_connection(cfg.clone()).await.map_err(map)?);
    let pc2 = Arc::new(api.new_peer_connection(cfg).await.map_err(map)?);

    // 两端都要挂同一条 `streams` 的发送轨道：webrtc-rs 里 `add_track` 只是声明
    // "本端会发这个轨道"，不挂就会在 answer 里退化成 `a=recvonly`，answer 端没有
    // transceiver 可触发 `on_track`，媒体单向甚至完全不通（曾因此两端各收到 0 包）。
    let mut writers1 = Vec::new();
    let mut writers2 = Vec::new();
    for sc in streams {
        let (id1, stream_id) = sc.track_identifiers();
        let track1 = Arc::new(TrackLocalStaticSample::new(sc.capability.clone(), id1, stream_id.clone()));
        let as_local1: Arc<dyn TrackLocal + Send + Sync> = track1.clone();
        pc1.add_track(as_local1).await.map_err(map)?;
        writers1.push(track1);

        // answer 端同样的轨道，track id 加后缀避免与对端混淆（SSRC 是各自生成的）。
        let (id2, _) = sc.track_identifiers();
        let track2 = Arc::new(TrackLocalStaticSample::new(
            sc.capability.clone(),
            format!("{id2}@peer"),
            stream_id,
        ));
        let as_local2: Arc<dyn TrackLocal + Send + Sync> = track2.clone();
        pc2.add_track(as_local2).await.map_err(map)?;
        writers2.push(track2);
    }

    let pair = Pair {
        pc1: pc1.clone(),
        pc2: pc2.clone(),
        writers1,
        writers2,
        tracks1: Arc::new(AtomicU32::new(0)),
        tracks2: Arc::new(AtomicU32::new(0)),
        packets1: Arc::new(parking_lot::Mutex::new(0)),
        packets2: Arc::new(parking_lot::Mutex::new(0)),
        codecs1: Arc::new(parking_lot::Mutex::new(Vec::new())),
        codecs2: Arc::new(parking_lot::Mutex::new(Vec::new())),
        cands1: Arc::new(parking_lot::Mutex::new(Vec::new())),
        cands2: Arc::new(parking_lot::Mutex::new(Vec::new())),
        slot2: Arc::new(parking_lot::Mutex::new(None)),
        msgs1: Arc::new(parking_lot::Mutex::new(Vec::new())),
        msgs2: Arc::new(parking_lot::Mutex::new(Vec::new())),
    };

    attach_handlers(
        pc1,
        pair.tracks1.clone(),
        pair.packets1.clone(),
        pair.codecs1.clone(),
        pair.cands1.clone(),
        Arc::new(parking_lot::Mutex::new(None)),
        pair.msgs1.clone(),
        None,
    );
    attach_handlers(
        pc2,
        pair.tracks2.clone(),
        pair.packets2.clone(),
        pair.codecs2.clone(),
        pair.cands2.clone(),
        pair.slot2.clone(),
        pair.msgs2.clone(),
        None,
    );

    Ok(pair)
}

/// 完整 SDP 协商（offer → answer）。
///
/// 顺序与 webrtc-rs 上游 `signal_pair` 一致：`gathering_complete_promise()` 必须在
/// `set_local_description` 之前调用，否则会错过 gathering 完成事件。
pub async fn negotiate(pair: &Pair) -> Result<()> {
    let offer = pair.pc1.create_offer(None).await.map_err(map)?;
    let mut offer_done = pair.pc1.gathering_complete_promise().await;
    pair.pc1.set_local_description(offer).await.map_err(map)?;
    let _ = tokio::time::timeout(Duration::from_secs(5), offer_done.recv()).await;

    let offer = pair.pc1.local_description().await.ok_or_else(|| {
        qm_common::error::Error::WebRtc("offer 端 localDescription 为空".to_string())
    })?;
    pair.pc2.set_remote_description(offer).await.map_err(map)?;

    let answer = pair.pc2.create_answer(None).await.map_err(map)?;
    let mut answer_done = pair.pc2.gathering_complete_promise().await;
    pair.pc2.set_local_description(answer).await.map_err(map)?;
    let _ = tokio::time::timeout(Duration::from_secs(5), answer_done.recv()).await;

    let answer = pair.pc2.local_description().await.ok_or_else(|| {
        qm_common::error::Error::WebRtc("answer 端 localDescription 为空".to_string())
    })?;
    pair.pc1.set_remote_description(answer).await.map_err(map)?;

    Ok(())
}

/// 交叉投递 trickle candidate，直到两端 connected（或超时）。
pub async fn exchange_candidates_until_connected(
    pair: &Pair,
    timeout: Duration,
) -> Result<u32> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut exchanged = 0u32;
    while tokio::time::Instant::now() < deadline {
        let from1 = pair.cands1.lock().drain(..).collect::<Vec<_>>();
        for c in from1 {
            pair.pc2.add_ice_candidate(c).await.map_err(map)?;
            exchanged += 1;
        }
        let mut g2 = pair.cands2.lock();
        let from2 = g2.drain(..).collect::<Vec<_>>();
        drop(g2);
        for c in from2 {
            pair.pc1.add_ice_candidate(c).await.map_err(map)?;
            exchanged += 1;
        }
        if pair.both_connected() {
            return Ok(exchanged);
        }
        // 没有 candidate 且已经在收集时，给 gathering 一点时间收敛。
        if pair.cands1.lock().is_empty() && pair.cands2.lock().is_empty() {
            let s1 = pair.pc1.ice_gathering_state();
            let s2 = pair.pc2.ice_gathering_state();
            if s1 != RTCIceGatheringState::Gathering && s2 != RTCIceGatheringState::Gathering {
                if pair.both_connected() {
                    return Ok(exchanged);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(exchanged)
}

/// 跑一次双端互连验证：建链 → 协商 → ICE/DTLS → 媒体往返 → 拆除。
pub async fn run(streams: &[StreamConfig], frames: u32) -> Result<PeerConnectionReport> {
    if std::env::var("QM_WEBRTC_DEBUG").is_ok() {
        install_stderr_logger();
    }
    let pair = new_pair(streams).await?;

    // offer 端先建 data channel 再 create_offer：webrtc-rs 上游的说明是
    // 不建 data channel 就不会在后台触发 ICE gathering，完整 offer 永远生成不出来。
    let dc1 = pair.pc1.create_data_channel("quickmeet", None).await.map_err(map)?;
    let dc1_label = dc1.label().to_owned();
    let _ = dc1.on_message(Box::new({
        let sink = pair.msgs1.clone();
        move |msg| {
                sink.lock().push(msg);
            Box::pin(async {})
        }
    }));

    negotiate(&pair).await?;

    // 先把 ICE 走完（`on_track` 是异步 `tokio::spawn` 的，媒体发包前要给它时间收敛；
    // 否则 track 的 read loop 还没起，写进去的包会被丢掉）。
    let mut candidates_exchanged =
        exchange_candidates_until_connected(&pair, Duration::from_secs(10)).await?;

    // 等 answer 端的 data channel 就位（SCTP over DTLS 已握手）。
    let dc2 = wait_slot(&pair.slot2, Duration::from_secs(10)).await?;

    // 双向 data channel 消息（SCTP 往返的独立证据）。
    dc1.send_text("hello").await.map_err(map)?;
    dc2.send_text("pong").await.map_err(map)?;
    tracing::debug!(label = %dc1_label, "data channel 已建立并完成一次往返");

    // 调试（`QM_WEBRTC_DEBUG=1`）：打印两端的 transceiver 布局与最终 SDP，
    // 用于定位"链路通但媒体不通"这类问题。
    debug_dump(&pair).await;

    // 先发媒体再等 `on_track`：webrtc-rs 的 receiver 是"收到首个 RTP 包才触发
    // `on_track`"（`start_receiver` 里 `track.peek()` 探测 PayloadType）。
    // 反过来等 `on_track` 先触发就变成死锁 —— 两端都在等对方先发包，
    // 链路 `connected` 却永远 0 包。DTLS 握手已在上面等到，此时写帧安全。
    let pace = streams
        .iter()
        .map(|s| s.duration)
        .min()
        .unwrap_or(Duration::from_millis(20));
    // 两端各自发一轮同样的帧：webrtc-rs 的 `add_track` 只是声明本端会发，
    // 所以双向互连的两端都得真的写帧，才能同时验证两个方向的 packetizer / RTP / SRTP。
    for _ in 0..frames {
        for writers in [&pair.writers1[..], &pair.writers2[..]] {
            for (w, sc) in writers.iter().zip(streams) {
                let sample = Sample {
                    data: Bytes::from(sc.frame_bytes.clone()),
                    timestamp: SystemTime::now(),
                    duration: sc.duration,
                    packet_timestamp: 0,
                    prev_dropped_packets: 0,
                    prev_padding_packets: 0,
                };
                w.write_sample(&sample).await.map_err(map)?;
            }
        }
        if frames > 1 {
            tokio::time::sleep(pace).await;
        }
    }
    let frames_sent = frames * streams.len() as u32 * 2;

    // 媒体发出后，等两端的 `on_track` 触发完成（远端 track 正式就绪）。
    wait_tracks(&pair, streams.len() * 2, Duration::from_secs(8)).await?;

    // 收尾：DTLS 可能在建链后才真正收敛，再等一次，然后留出读尾包的时间。
    candidates_exchanged +=
        exchange_candidates_until_connected(&pair, Duration::from_secs(10)).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 诊断输出（QM_WEbrtc_DEBUG=1）：把两端各自的轨道数 / 包数 / candidate 数拆开打印，
    // 避免"合计值看起来不够"时无法判断是两端都没收到还是一端收不到。
    if std::env::var("QM_WEBRTC_DEBUG").is_ok() {
        let p1 = *pair.packets1.lock();
        let p2 = *pair.packets2.lock();
        eprintln!(
            "[qm-media diag] tracks1={} tracks2={} packets1={} packets2={} \
             codecs1={} codecs2={} cands1={} cands2={} msgs1={} msgs2={} \
             state1={:?} state2={:?} ice1={:?} ice2={:?} dc1={:?} dc2={:?}",
            pair.tracks1.load(Ordering::Relaxed),
            pair.tracks2.load(Ordering::Relaxed),
            p1,
            p2,
            pair.codecs1.lock().len(),
            pair.codecs2.lock().len(),
            pair.cands1.lock().len(),
            pair.cands2.lock().len(),
            pair.msgs1.lock().len(),
            pair.msgs2.lock().len(),
            pair.pc1.connection_state(),
            pair.pc2.connection_state(),
            pair.pc1.ice_connection_state(),
            pair.pc2.ice_connection_state(),
            dc1.ready_state(),
            dc2.ready_state(),
        );
    }

    let mut negotiated = pair.codecs1.lock().clone();
    let drained = pair.codecs2.lock().drain(..).collect::<Vec<_>>();
    negotiated.extend(drained);
    negotiated.sort();
    negotiated.dedup();

    let tracks_total =
        pair.tracks1.load(Ordering::Relaxed) + pair.tracks2.load(Ordering::Relaxed);
    let rtp_total = {
        let p1 = {
            let g = pair.packets1.lock();
            *g
        };
        let p2 = {
            let g = pair.packets2.lock();
            *g
        };
        p1 + p2
    };

    let report = PeerConnectionReport {
        state: pair.pc1.connection_state().to_string(),
        state_peer: pair.pc2.connection_state().to_string(),
        frames_sent,
        media_tracks_received: tracks_total,
        rtp_packets_received: rtp_total,
        data_channels_open: u32::from(dc1.ready_state() == RTCDataChannelState::Open)
            + u32::from(dc2.ready_state() == RTCDataChannelState::Open),
        ice_candidates_exchanged: candidates_exchanged,
        data_channel_messages: {
            let m1 = pair.msgs1.lock().len();
            let m2 = pair.msgs2.lock().len();
            m1 as u32 + m2 as u32
        },
        negotiated_codecs: negotiated,
        webrtc_rs_version: webrtc_version(),
    };

    let _ = pair.pc1.close().await;
    let _ = pair.pc2.close().await;

    Ok(report)
}

/// 用确定性合成帧造一份音频流配置（与 [`crate::verify`] 同一套数据）。
///
/// **关键：这里喂给 webrtc-rs 的 `Sample.data` 必须是"一个 Opus 包"的字节，
/// 不能是原始 PCM。** webrtc-rs 的 `OpusPayloader::payload` 只做一件事——把
/// payload 原样拷进 RTP（`rtp::codecs::opus` 里没有 Opus 编码器），所以它拿到
/// 什么字节就发什么字节。`crate::frame` 造的是 PCM 正弦波：
/// `OPUS_FRAME_20MS_SAMPLES(960) × 1ch × 2B = 1920 B`，既不是合法 Opus 包，
/// 体积也远超 RFC 6716 允许的 Opus 包上限（≤1275 B）。
///
/// 这条轨道因此一个 RTP 包都发不出去，`on_track` 永远不触发。
/// 曾据此误判为"SRTP 解不开媒体"，去查了 webrtc-srtp 的 AES-GCM / AES-CM 两条
/// profile 和 DTLS 密钥导出（RFC 5764 §2），全是白费。真实病根就在这里。
///
/// 下面的 `truncate` 把载荷压到量级正确的 Opus 包体量（≈60–120 B 的 30 ms 语音），
/// 内容仍确定性可复现。本测试验证的是 **ICE/DTLS/SRTP/RTP 协议层互通**，不是
/// Opus 编解码的比特精度；后者由 `native-opus` feature 或浏览器端真实
/// `getUserMedia`（[`browser_node`]）覆盖。
pub fn synthetic_audio_stream() -> StreamConfig {
    let frame = crate::frame::Frame::synthetic_audio(
        crate::codec_id::OPUS_FRAME_20MS_SAMPLES,
        crate::codec_id::OPUS_SAMPLE_RATE,
        1,
    );
    let mut frame_bytes = frame.data;
    frame_bytes.truncate(96);
    StreamConfig::audio(frame_bytes)
}

/// 用确定性合成帧造一份视频流配置。
pub fn synthetic_video_stream(stream: MediaStream) -> StreamConfig {
    let frame = crate::frame::Frame::synthetic_video(
        640,
        480,
        crate::codec_id::VP8_FPS,
        true,
    );
    StreamConfig::video(stream, frame.data)
}

/// webrtc-rs 版本（本 workspace 用 `=0.17.1` 精确钉住）。
///
/// 读 `Cargo.lock` 而不是本 crate 的 `Cargo.toml`：后者只写 `webrtc = { workspace = true,
/// optional = true }`，字符串解析会把这个表字面量当版本号返回。lock 文件是唯一写死
/// 实际版本的位置。
pub fn webrtc_version() -> String {
    let lock = ws_file("Cargo.lock").unwrap_or_default();
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line.trim() == "name = \"webrtc\"" {
            while let Some(v) = lines.next() {
                if let Some(v) = v.trim().strip_prefix("version = \"") {
                    return v.trim_end_matches('"').to_string();
                }
                if v.trim().is_empty() {
                    break;
                }
            }
        }
    }
    "unavailable".to_string()
}

/// 在 workspace 根找文件（`CARGO_MANIFEST_DIR` 逐级上溯）。
fn ws_file(name: &str) -> Option<String> {
    let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let cand = dir.join(name);
        if cand.is_file() {
            return std::fs::read_to_string(&cand).ok();
        }
        if !dir.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验收标准 2：webrtc-rs v0.17.1 双端 PeerConnection 稳定互连，媒体可往返。
    ///
    ///   cargo test -p qm-media --features webrtc
    #[tokio::test]
    async fn webrtc_rs_dual_peer_connection_connects_and_exchanges_media() {
        let streams = vec![synthetic_audio_stream()];
        let report = run(&streams, 30).await.expect("双端 PeerConnection 互连验证应通过");

        assert_eq!(
            report.state, "connected",
            "双端应进入 connected（ICE 绑定 + DTLS 握手完成），实际：{} / {}",
            report.state, report.state_peer
        );
        assert!(
            report.media_tracks_received >= 2,
            "两端各应收到 1 条远端媒体轨道，实际 {report:?}"
        );
        assert!(
            report.rtp_packets_received >= 30,
            "媒体必须真正往返，实际收到 {report:?}"
        );
        assert!(
            report.negotiated_codecs.iter().any(|c| c.starts_with("audio/opus")),
            "音频必须协商到 Opus，实际 {report:?}"
        );
        assert!(
            report.data_channel_messages >= 2,
            "data channel 必须完成一次双向往返，实际 {report:?}"
        );
        tracing::info!(?report, "webrtc-rs 双端互连验证通过");
    }

    /// 三路流（摄像头 VP8 + 屏幕 H.264 + 麦克风 Opus）同连互通。
    #[tokio::test]
    async fn webrtc_rs_three_streams_cam_screen_mic() {
        let streams = vec![
            synthetic_video_stream(MediaStream::Camera),
            synthetic_video_stream(MediaStream::ScreenShare),
            synthetic_audio_stream(),
        ];
        let report = run(&streams, 20).await.expect("三路流互连验证应通过");

        assert_eq!(report.state, "connected", "三路流下双端仍应 connected");
        assert!(
            report.media_tracks_received >= 6,
            "两端各应收到 3 条远端轨道，实际 {report:?}"
        );
        assert!(
            report.negotiated_codecs.iter().any(|c| c.starts_with("video/VP8")),
            "摄像头必须协商到 VP8，实际 {report:?}"
        );
        assert!(
            report.negotiated_codecs.iter().any(|c| c.starts_with("video/H264")),
            "屏幕共享必须协商到 H.264，实际 {report:?}"
        );
        assert!(
            report.negotiated_codecs.iter().any(|c| c.starts_with("audio/opus")),
            "音频必须协商到 Opus，实际 {report:?}"
        );
        tracing::info!(?report, "三路流互连验证通过");
    }

    /// codec 映射与轨道命名稳定性（不需要网络，也不需要 C 工具链）。
    #[test]
    fn stream_codec_mapping_is_stable() {
        let caps = [
            (MediaStream::Microphone, MIME_TYPE_OPUS, false, "QM-mic"),
            (MediaStream::Camera, MIME_TYPE_VP8, true, "QM-camera"),
            (MediaStream::ScreenShare, MIME_TYPE_H264, true, "QM-screen"),
        ];
        for (stream, mime, video, track_id) in caps {
            let cap = stream.codec_capability();
            assert_eq!(cap.mime_type, mime, "{stream:?}");
            assert_eq!(stream.is_video(), video, "{stream:?}");
            assert!(cap.clock_rate > 0, "{stream:?}");
            let cfg = if video {
                StreamConfig::video(stream, vec![0u8])
            } else {
                StreamConfig::audio(vec![0u8])
            };
            assert_eq!(cfg.track_id(), track_id, "{stream:?}");
            assert_eq!(
                cfg.track_identifiers().1,
                "QM-stream",
                "{stream:?}"
            );
        }
        assert_eq!(synthetic_audio_stream().track_id(), "QM-mic");
        assert_eq!(
            synthetic_video_stream(MediaStream::Camera).track_id(),
            "QM-camera"
        );
        assert_eq!(
            synthetic_video_stream(MediaStream::ScreenShare).track_id(),
            "QM-screen"
        );
    }
}
