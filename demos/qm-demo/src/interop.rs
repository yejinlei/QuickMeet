#![allow(dead_code, unused_imports)]
//! QuickMeet 浏览器互通验证入口（YEJ-110 验收标准 2 / 3 / 5）。
//!
//! 起一条真实的 webrtc-rs `PeerConnection`（SFU 侧）挂进 ICE 网关内存态，
//! 并同时在信令端口 + 2 上开一个真正的 HTTP 网关：浏览器 tab 打开验证页就能
//! 作为对端完成 ICE/DTLS/SRTP/RTP 全链路互通。
//!
//! 用法：
//! ```text
//! cargo run --release -- --interop --stream camera --duration 60
//! cargo run --release -- --interop --stream screen --room demo --h264
//! ```
//!
//! 验证页地址打印在启动横幅里（默认 `http://127.0.0.1:8083/`）；
//! 进程会一直跑到 `--duration` 结束，期间每 2s 打印一次 SFU 侧统计。
//!
//! 设计要点：SFU 与网关同进程，所以 SFU 直接读网关内存态（`get_sdp` /
//! `peer_ice` / `add_local_ice`），不必给自己发 HTTP 请求；浏览器侧走
//! 标准 HTTP 端点。
//!
//! 并发注意：本机 headless 自动化实测过——把「每 2s 统计」写成主流程里的
//! `sleep(2s)` 会让协作运行时被这个 future 占住，推帧与信令喂星任务拿不到
//! 调度（SFU 永不发布 candidate，浏览器永远停在 disconnected）。因此统计、
//! 推帧、信令喂星三件事各自独立 task，主流程只做等待与收尾；所有睡眠都
//! 是短睡眠 + `yield`，不做秒级阻塞。

use std::io::{self, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use qm_media::peer_connection::browser_node::BrowserNode;
use qm_media::peer_connection::codec_assets;
use qm_media::peer_connection::StreamConfig;
use qm_media::peer_connection::RTCIceServer;
use qm_signaling::ice_gateway::{IceGatewayState, start_gateway};

/// 输出一行并立即 flush（重定向到文件时也是实时可见的）。
///
/// 每次调用都新取一个 `StdoutLock`——锁不跨 `await`，所以 `Say` 不会引入
/// `!Send` 的共享状态；`flush()` 保证调用方看到的顺序就是写盘顺序。
fn say(msg: String) {
    let mut lock = io::stdout().lock();
    let _ = writeln!(lock, "{msg}");
    let _ = lock.flush();
}

/// 一行 SFU 侧统计（统计任务与收尾共用，字段可直接断言）。
fn stats_line(sid: &str, node: &BrowserNode, local_cands: u32) {
    let r = node.report();
    say(format!(
        "[interop] sid={sid} state={} tracks={} rtp_pkts={} frames_sent={} \
         cands_local={} cands_remote={} codecs={:?}",
        r.state,
        r.media_tracks_received,
        r.rtp_packets_received,
        r.frames_sent,
        local_cands,
        r.ice_candidates_exchanged,
        r.negotiated_codecs,
    ));
}

/// 按 `stream` / `h264` 组合出本端流配置。
///
/// 视频：`screen` → H.264 目标；`camera` → VP8 目标（`--h264` 可切换）。
/// 音频恒定 Opus（浏览器只解码 Opus，没有降级路径）。
///
/// **这里喂的是真实码流**（`codec_assets`）：VP8 是 libvpx 关键帧、H.264 是
/// x264 的 SPS+PPS+IDR 组、Opus 是 libopus 20ms 包。webrtc-rs 的 payloader
/// 只负责把已编码字节打片成 RTP，不会自己编码——喂合成帧能让浏览器收到
/// 完整帧（`framesReceived > 0`）却解不出画面（`framesDecoded == 0`），
/// 那不算"真实 VP8/H.264/Opus 互通"。`frame_bytes` 只是首帧占位，实际喂帧
/// 在推流循环里按索引循环取（见 [`push_frame_index`]）。
pub fn build_streams(stream: &str, h264: bool) -> Vec<StreamConfig> {
    // 启动即校验码流资产：有问题在这里报错，而不是在浏览器表现为
    // 「收到 N 帧、解码 0 帧」。
    let (v, h, o) = codec_assets::validate_all().unwrap_or_else(|e| {
        panic!("码流资产校验失败：{e}")
    });
    eprintln!(
        "[interop] 码流资产已校验：VP8 {v} 帧 / H.264 {h} 组 / Opus {o} 包"
    );

    let mut out = Vec::new();
    match stream {
        "screen" => {
            // 屏幕共享内容静态、压缩率高，优先 H.264；对端不支持时由
            // `codec_negotiation` 降级到 VP8（验收标准 4）。
            out.push(codec_assets::h264_video_stream());
        }
        _ => {
            out.push(if h264 {
                codec_assets::h264_video_stream()
            } else {
                codec_assets::vp8_video_stream()
            });
        }
    }
    out.push(codec_assets::opus_audio_stream());
    out
}

/// 取第 `i` 条轨道要喂的第 `n` 个载荷字节（循环取资产帧）。
///
/// `i == 0` 是视频轨，其余是音频轨。视频轨按协商目标选 VP8 或 H.264
/// 资产——`build_streams` 与这里读同一个 `capability.mime_type`，两边
/// 不可能分叉。
fn push_frame_index(_i: usize, stream: &StreamConfig, n: usize) -> Vec<u8> {
    if !stream.video {
        return codec_assets::opus_packet(n);
    }
    if stream.capability.mime_type.eq_ignore_ascii_case("video/H264") {
        codec_assets::h264_frame(n)
    } else {
        codec_assets::vp8_frame(n)
    }
}

/// 单条轨道的送端节奏统计。
#[derive(Debug, Clone)]
struct PaceSummary {
    /// 本轨**首帧真实写入**墙钟（unix ms，0 = 没写出过样本）。
    first_write_unix_ms: u64,
    /// 轨道序号（0 = 视频，其后为音频）
    index: usize,
    /// codec 名称（报告里直接可读）
    mime: String,
    /// 目标帧间隔（ms）
    step_ms: u64,
    /// 实际写出的样本数
    ticks: u32,
    /// 相邻写入最大间隔（ms）——远超 `step_ms` 说明送端自己卡过
    worst_gap_ms: u64,
    /// 相邻写入 P95 间隔（ms）——比最大值更能反映常态节奏
    p95_gap_ms: u64,
}

/// 写入共享锚点：已有值就不覆盖（首帧 = 最早那次写入）。
fn get_or_insert_ms(slot: &mut Option<u64>, st: SystemTime) {
    if slot.is_none() {
        if let Ok(d) = st.duration_since(SystemTime::UNIX_EPOCH) {
            *slot = Some(d.as_millis() as u64);
        }
    }
}

/// 相邻间隔序列的最大值。
fn worst_gap(gap: &[u64]) -> u64 {
    gap.iter().copied().max().unwrap_or(0)
}

/// 相邻间隔序列的 P95（升序下标取整，无外插）。
fn p95_gap(gap: &[u64]) -> u64 {
    if gap.is_empty() {
        return 0;
    }
    let mut s = gap.to_vec();
    s.sort_unstable();
    s[s.len() * 95 / 100]
}

/// 驱动**单条轨道**：按它自己的帧时长连续写样本，直到 writer 断开或出错。
///
/// 节奏用 **drift-corrected** 的下次到点时间（`next += step`），而不是
/// 「写完就把基线重置成 now」。`write_sample` 要做分片 + SRTP 加密，单次
/// 就有十几毫秒；若每次都把基线重置，每帧都在吃掉自己的处理开销，
/// 十几秒后整条时间轴就滞后到听感可见（实测音频相邻写入间隔从 20 ms
/// 涨到 1.7 s，浏览器只能靠 jitter buffer 插空补，表现为断续）。
///
/// 追赶上限 250 ms：欠账再多也不无限加速——那样会为了补历史把 send
/// buffer 写爆，反而更慢。
async fn drive_track(
    index: usize,
    pusher: Arc<BrowserNode>,
    stream: &StreamConfig,
    first_write_ms: &Mutex<Option<u64>>,
) -> anyhow::Result<PaceSummary> {
    let mime = stream.capability.mime_type.clone();
    let step_ms = stream.duration.as_millis().max(1) as u64;
    let step = Duration::from_millis(step_ms);
    let budget = Duration::from_millis(250);
    let mut ticks = 0u32;
    let mut gap: Vec<u64> = Vec::new();
    let mut last: Option<Instant> = None;
    let mut next = Instant::now();
    let mut first_write: Option<SystemTime> = None;

    loop {
        match pusher.report().state.as_str() {
            "failed" | "closed" => break,
            "connected" | "completed" => {}
            // 握手完成前不写：DTLS 还没建起来时 `write_sample` 全部失败
            // （`SessionSRTP has been closed`），白白烧配额。
            _ => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        }
        let now = Instant::now();
        if now < next {
            tokio::time::sleep(next - now).await;
            continue;
        }
        // 欠账超过 250 ms 就放弃追赶，重置时间轴。
        if next + budget < now {
            next = now + step;
        } else {
            next += step;
        }
        let data = push_frame_index(index, stream, ticks as usize);
        let wnow = Instant::now();
        if first_write.is_none() {
            let st = SystemTime::now();
            first_write = Some(st);
            // 共享锚点：只在**第一次**写入时写一次，后续轨道不覆盖。
            if let Ok(mut g) = first_write_ms.lock() {
                get_or_insert_ms(&mut g, st);
            }
        }
        if let Some(prev) = last {
            gap.push(wnow.duration_since(prev).as_millis() as u64);
        }
        last = Some(wnow);
        if let Err(e) = pusher.push_bytes_to_writer(index, stream, data).await {
            return Err(anyhow::anyhow!(
                "轨道 #{index}（{mime}）写入中断：{e}"
            ));
        }
        ticks += 1;
    }

    Ok(PaceSummary {
        first_write_unix_ms: first_write
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        index,
        mime,
        step_ms,
        ticks,
        worst_gap_ms: worst_gap(&gap),
        p95_gap_ms: p95_gap(&gap),
    })
}

/// 汇总打印各轨道送端节奏（报告里直接可比对）。
fn report_pacing(summaries: Vec<PaceSummary>) {
    for s in summaries {
        say(format!(
            "[interop] 送端节奏 #{}（{}）：目标帧间隔 {step} ms，写出 {ticks} 个样本，\
             相邻写入最大间隔 {worst} ms / P95 {p95} ms，首帧写入墙钟 {fw} ms",
            s.index,
            s.mime,
            step = s.step_ms,
            ticks = s.ticks,
            worst = s.worst_gap_ms,
            p95 = s.p95_gap_ms,
            fw = s.first_write_unix_ms,
        ));
    }
}

/// 从 `config.ice` 构造 SFU 侧的 `Vec<RTCIceServer>`。
///
/// * STUN URL → 无认证 server；
/// * TURN URL → 优先用 `static_auth_secret` 签发临时凭证（`EphemeralTurnCred`），
///   否则回退到静态 `turn_username` / `turn_credential`；
/// * `config.ice` 全空 → 空 vec（内网 host candidate 直连，Epic 约束 3）。
///
/// `user` 是签发临时凭证的客户端标识（SFU 侧固定用 `"sfu"` 保证稳定）。
fn build_ice_servers(
    ice: &qm_common::IceSettings,
    user: &str,
) -> Vec<RTCIceServer> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out: Vec<RTCIceServer> = Vec::new();
    for url in &ice.stun_urls {
        if url.trim().is_empty() {
            continue;
        }
        out.push(RTCIceServer {
            urls: vec![url.clone()],
            ..Default::default()
        });
    }
    for url in &ice.turn_urls {
        if url.trim().is_empty() {
            continue;
        }
        // 优先 HMAC 临时凭证（QuickRelay use-auth-secret），无密钥才回退静态。
        let (username, credential) = if ice.ephemeral_enabled() {
            let c = qm_signaling::ice_dispatch::issue_ephemeral_turn_cred(
                user,
                ice.static_auth_secret.as_bytes(),
                ice.ttl_secs(),
                now,
            );
            (c.username, c.credential)
        } else if !ice.turn_username.trim().is_empty() {
            (ice.turn_username.clone(), ice.turn_credential.clone())
        } else {
            continue; // 无凭证的 TURN URL 对 SFU 无用，直接跳过
        };
        out.push(RTCIceServer {
            urls: vec![url.clone()],
            username,
            credential,
            ..Default::default()
        });
    }
    out
}

/// 跑浏览器互通/多人会话，直到 `deadline` 到期。
///
/// 网关与 SFU Hub 同进程：HTTP 网关对外（浏览器），Hub 直接读网关内存态，
/// 每个 browser session 对应一个 BrowserNode，Hub 维护所有节点的 payload
/// 互相转发，实现 1:1 / 1:N / N:N 媒体通路。
pub async fn run_interop_session(
    room: String,
    streams: Vec<StreamConfig>,
    deadline: Duration,
    gateway_port: u16,
    bind_host: String,
    mcu: bool,
    ice: qm_common::IceSettings,
) -> Result<()> {
    let gateway = IceGatewayState::for_local(bind_host.clone(), gateway_port).with_ice(Some(ice.clone()));
    let port = gateway.listen_port();
    let gw_url = format!("http://{bind_host}:{port}");

    // 起真正的 HTTP 网关（浏览器从 `gw_url` 接入）。
    let gw_http = gateway.clone();
    tokio::spawn(async move {
        if let Err(e) = start_gateway(gw_http).await {
            tracing::error!(err = %e, "ICE 网关退出");
        }
    });

    let sfu_sid = gateway.register(&room, "sfu");
    let sfu_ip = bind_host
        .parse::<std::net::IpAddr>()
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    gateway.set_remote_addr(&sfu_sid, std::net::SocketAddr::new(sfu_ip, 0));
    let streams_arc = Arc::new(streams);

    // SFU 自身的 ICE servers：STUN 让浏览器找到 SFU 公网地址，TURN 兜底中继。
    // 统一由 config.ice 给出（不再依赖环境变量），TURN 凭证用 HMAC-SHA1 临时签发
    // （与网关同一算法，QuickRelay/coturn 的 use-auth-secret 约定）。
    // 内网部署 config.ice 留空 → 空数组（host candidate 直连，Epic 约束 3）。
    let ice_servers = build_ice_servers(&ice, "sfu");
    let ice_log: Vec<String> = ice_servers.iter().map(|s| s.urls.join("/")).collect();
    tracing::info!(?ice_log, "互通 SFU ICE servers（来自 config.ice）");

    // ===== 多人 SFU Hub（可选 MCU 混流模式）=====
    let hub = if mcu {
        use qm_media::mcu_engine::McuEngineConfig;
        let cfg = McuEngineConfig {
            room_id: room.clone(),
            ..Default::default()
        };
        tracing::info!(
            room = %room,
            layout = ?cfg.layout,
            width = cfg.width,
            height = cfg.height,
            fps = cfg.fps,
            bitrate_kbps = cfg.video_bitrate_kbps,
            "MCU 混流模式已启用（ffmpeg 合成单路）"
        );
        Arc::new(crate::hub::Hub::with_mcu(Some(cfg)))
    } else {
        Arc::new(crate::hub::Hub::new())
    };

    let hub_mode = if mcu {
        "MCU 混流（ffmpeg 合成单路，2×2 拼接）"
    } else {
        "Hub 透传（每个 browser tab → 独立 BrowserNode，1:1 / N:N）"
    };

    say(format!(
        "\n=== QuickMeet 多人互通（Hub 转发）===\n\
         网关   : {}/\n\
         房间   : room={room}（多人 tab 自动加入）\n\
         本端流 : {} 条（{}）\n\
         Hub 模式 : {}\n\
         实时观察 : {}/sessions\n\
         等浏览器打开验证页并点「开始互通」；最长等 {}s。\n",
        gw_url,
        streams_arc.len(),
        streams_arc
            .iter()
            .map(|s| s.capability.mime_type.as_str())
            .collect::<Vec<_>>()
            .join(" / "),
        hub_mode,
        gw_url,
        deadline.as_secs(),
    ));

    // ===== accept loop：每 500ms 扫一次 gateway，处理新 browser session =====
    let gateway_for_loop = gateway.clone();
    let hub_for_loop = hub.clone();
    let streams_for_loop = streams_arc.clone();
    let ice_for_loop = ice_servers.clone();
    let deadline_at = Instant::now() + deadline;
    let handled: Arc<parking_lot::Mutex<std::collections::HashSet<String>>> =
        Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new()));
    let gateway_for_tasks = gateway.clone();

    tokio::spawn(async move {
        loop {
            if Instant::now() >= deadline_at {
                break;
            }

            let summaries = gateway_for_loop.all_sessions();
            for summary in summaries {
                if summary.role != "browser" {
                    continue;
                }
                let was_new = {
                    let mut h = handled.lock();
                    h.insert(summary.sid.clone())
                };
                if !was_new {
                    continue;
                }
                say(format!(
                    "[hub] 发现新 browser session sid={}（room={}）",
                    summary.sid, summary.room
                ));

                // 为这个 browser session 起一个独立 task：建 BrowserNode、
                // 等 offer、answer、Hub.register、candidate 转发、周期统计。
                let gateway_t = gateway_for_tasks.clone();
                let hub_t = hub_for_loop.clone();
                let streams_t = streams_for_loop.clone();
                let ice_t = ice_for_loop.clone();
                let sid_t = summary.sid.clone();
                tokio::spawn(async move {
                    let node = match BrowserNode::new(
                        sid_t.clone(),
                        &streams_t,
                        ice_t,
                        Some(hub_t.make_payload_cb(sid_t.clone())),
                    )
                    .await
                    {
                        Ok(n) => Arc::new(n),
                        Err(e) => {
                            say(format!(
                                "[hub] sid={sid_t} BrowserNode::new 失败：{e}"
                            ));
                            return;
                        }
                    };
                    say(format!(
                        "[hub] sid={sid_t} BrowserNode 已创建，等浏览器 offer"
                    ));

                    // 等浏览器提交 offer
                    let mut offer: Option<String> = None;
                    let offer_deadline = Instant::now()
                        + Duration::from_secs(120);
                    while Instant::now() < offer_deadline {
                        if let Some((_, sdp)) = gateway_t.peer_sdp(&sid_t) {
                            offer = Some(sdp);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let offer = match offer {
                        Some(s) => s,
                        None => {
                            say(format!(
                                "[hub] sid={sid_t} 等 offer 超时 120s，放弃"
                            ));
                            return;
                        }
                    };

                    let answer = match node.apply_offer(&offer).await {
                        Ok(a) => a,
                        Err(e) => {
                            say(format!(
                                "[hub] sid={sid_t} apply_offer 失败：{e}"
                            ));
                            return;
                        }
                    };
                    let answer_len = answer.len();
                    // answer 写给**这个 browser** 的 `peer_sdp` 桶（按 sid 直接
                    // 寻址）。Hub 下 1 个 SFU 对 N 个 browser，每个 browser 的
                    // PeerConnection 各自独立，answer 不能存到 SFU 自己的桶里。
                    gateway_t.set_peer_sdp(&sid_t, "answer", answer);
                    say(format!(
                        "[hub] sid={sid_t} answer 已发送（{answer_len} 字节）"
                    ));

                    // 注册进 Hub → 从此 Hub 会把其他节点的 payload 写进这个节点的 writers
                    hub_t.register(sid_t.clone(), node.clone());
                    say(format!(
                        "[hub] sid={sid_t} 已加入 Hub（当前共 {} 个节点）",
                        hub_t.len()
                    ));

                    // ===== candidate 转发（每个 BrowserNode 独立 feeder =====
                    let node_f = node.clone();
                    let gw_f = gateway_t.clone();
                    let sid_f = sid_t.clone();
                    tokio::spawn(async move {
                        let mut seen_remote = 0usize;
                        let mut published =
                            std::collections::HashSet::new();
                        loop {
                            let incoming = gw_f.peer_ice(&sid_f);
                            while seen_remote < incoming.len() {
                                let c = &incoming[seen_remote];
                                seen_remote += 1;
                                let _ =
                                    node_f.add_remote_candidate_init(c).await;
                            }
                            let mine = node_f.drain_ice_candidates();
                            for c in mine {
                                let idx = c.sdp_mline_index.unwrap_or(0);
                                let mid = match c.sdp_mid {
                                    Some(m) if !m.is_empty() => m,
                                    _ => idx.to_string(),
                                };
                                let key = c.candidate.clone();
                                if !published.insert(key) {
                                    continue;
                                }
                                // SFU 自己的 candidate 写给**这个 browser** 的
                                // `peer_ice` 桶（按 sid 直接寻址）。浏览器经
                                // `GET /session/{sid}/peer-ice` 读到。
                                gw_f.add_peer_ice(
                                    &sid_f,
                                    serde_json::json!({
                                        "candidate": c.candidate,
                                        "sdpMid": mid,
                                        "sdpMLineIndex": idx,
                                    }),
                                );
                            }
                            tokio::time::sleep(Duration::from_millis(20))
                                .await;
                        }
                    });

                    // ===== 周期统计 =====
                    let node_r = node.clone();
                    let sid_r = sid_t.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            stats_line(&sid_r, &node_r, 0);
                        }
                    });
                });
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    // ===== MCU 引擎周期统计（仅在 MCU 模式输出，便于排查合成链路）=====
    if let Some(eng) = hub.mcu_engine() {
        let hub_stat = hub.clone();
        tokio::spawn(async move {
            let mut last_rebuild: u64 = eng.rebuild_count();
            let mut last_out: u32 = eng.output_frames();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                // 引擎重建：ffmpeg 需要**新鲜关键帧**才能解出各输入流参数并产帧。
                // 现有参与者只发增量帧（浏览器仅在轨道开始 + 收到 PLI 时回关键帧），
                // 一次 PLI 不可靠——浏览器回的那个关键帧可能恰在 ffmpeg 探测窗口
                // 之外到达。这里记录重建事件（打日志），真正救活由下方
                // "未产帧即持续 PLI"兜底。
                let rc = eng.rebuild_count();
                if rc != last_rebuild {
                    last_rebuild = rc;
                    say("[mcu] 引擎已重建，向浏览器请求视频关键帧（PLI）".to_string());
                }
                // 引擎有输入但 2s 内没产帧（饿死/等待关键帧）：持续请求关键帧。
                // 每个 PLI 让浏览器回一个关键帧，反复发保证 ffmpeg 探测窗口或
                // 解码循环内始终有新鲜关键帧流入，直到引擎恢复产帧。引擎正常
                // 时 15fps × 2s ≈ 30 帧，out_frames 必然增长，不会误触发。
                let cur_out = eng.output_frames();
                if eng.active_inputs() > 0 && cur_out == last_out {
                    hub_stat.request_keyframes();
                }
                last_out = cur_out;
                let mut slots = Vec::new();
                for i in 0..eng.slot_count() {
                    slots.push(eng.slot_sent(i));
                }
                say(format!(
                    "[mcu] inputs={} active={} out_frames={} slots_sent={:?} sig={:#x} vp={} noslot={} feedfail={} delivered_bytes={} delivered_pkts={}",
                    eng.active_inputs(),
                    eng.participant_count(),
                    eng.output_frames(),
                    slots,
                    eng.active_slot_signature(),
                    hub_stat.video_payload_count(),
                    hub_stat.mcu_no_slot_count(),
                    hub_stat.mcu_feed_fail_count(),
                    hub_stat.mcu_delivered_bytes(),
                    hub_stat.mcu_delivered_packets(),
                ));
            }
        });
    }

    // ===== 主流程：等 deadline =====
    say(format!(
        "[hub] accept loop 已启动，等浏览器接入。Hub 当前 {} 个节点",
        hub.len()
    ));
    tokio::time::sleep(deadline).await;

    say(format!(
        "\n=== 互通结果（Hub 转发，{} 个节点）===",
        hub.len()
    ));
    let final_report = hub.nodes().clone();
    for entry in &final_report {
        say(format!(
            "  sid={} {:?}",
            entry.sid,
            entry.node.report()
        ));
        entry.node.close().await;
    }
    Ok(())
}

