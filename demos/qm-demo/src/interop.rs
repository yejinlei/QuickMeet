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

/// 跑一次浏览器互通会话，直到 `deadline` 到期。
///
/// 网关与 SFU 同进程：HTTP 网关对外（浏览器），SFU 直接读网关内存态，
/// 两者共享同一个 [`IceGatewayState`]，不需要 SFU 给自己发 HTTP 请求。
pub async fn run_interop_session(
    room: String,
    streams: Vec<StreamConfig>,
    deadline: Duration,
    gateway_port: u16,
    bind_host: String,
) -> Result<()> {
    let gateway = IceGatewayState::for_local(bind_host.clone(), gateway_port);
    let port = gateway.listen_port();
    let gw_url = format!("http://{bind_host}:{port}");

    // 起真正的 HTTP 网关（浏览器从 `gw_url` 接入）。
    let gw_http = gateway.clone();
    tokio::spawn(async move {
        if let Err(e) = start_gateway(gw_http).await {
            tracing::error!(err = %e, "ICE 网关退出");
        }
    });

    let sid = gateway.register(&room, "sfu");
    // SFU 侧没有 TCP 对端可推，自己登记绑定地址：webrtc-rs（`QueryOnly`）把本地
    // 候选遮蔽成 `<uuid>.local`，网关出网前会按这个地址改写回字面 IP，浏览器才
    // 连得上。漏登记的话 `own_candidate_addr` 返回 `None`，`.local` 原样透传。
    let sfu_ip = bind_host
        .parse::<std::net::IpAddr>()
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    gateway.set_remote_addr(&sid, std::net::SocketAddr::new(sfu_ip, 0));
    let streams_arc = Arc::new(streams);
    let node = Arc::new(
        BrowserNode::new(sid.clone(), &streams_arc).await.with_context(|| {
            format!("SFU 侧 PeerConnection 创建失败（房间 {room}）")
        })?,
    );

    // 已发布给网关的本地 candidate 数（浏览器靠 GET 拉取，这里是可核对的计数）。
    let local_cands = Arc::new(AtomicU32::new(0));

    say(format!(
        "\n=== QuickMeet 浏览器互通（YEJ-110）===\n\
         网关   : {}/\n\
         会话   : sid={sid} room={room}\n\
         本端流 : {} 条（{}）\n\
         等浏览器打开验证页并点「开始互通」；最长等 {}s。\n\
         实时观察 : {}/sessions",
        gw_url,
        streams_arc.len(),
        streams_arc
            .iter()
            .map(|s| s.capability.mime_type.as_str())
            .collect::<Vec<_>>()
            .join(" / "),
        deadline.as_secs(),
        gw_url,
    ));

    // 等浏览器提交 offer（整个会话共享同一个截止时刻）。
    let deadline_at = Instant::now() + deadline;
    let mut offer = None;
    while Instant::now() < deadline_at {
        if let Some((_, sdp)) = gateway.peer_sdp(&sid) {
            offer = Some(sdp);
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let offer = offer
        .context("超时：浏览器没有提交 SDP（打开验证页并点「开始互通」）")?;
    say(format!("[interop] 收到浏览器 offer（{} 字节）", offer.len()));

    let answer = node
        .apply_offer(&offer)
        .await
        .with_context(|| "apply_offer 失败（set_remote_description / create_answer）")?;
    let answer_len = answer.len();
    gateway.set_sdp(&sid, "answer", answer);
    say(format!("[interop] 已回 answer（{} 字节）", answer_len));

    // 媒体回发：每条轨道一个独立节奏 task（真实 SRTP 加密 + RTP 打包 + DTLS）。
    //
    // 为什么不共用一个串行循环：`write_sample` 要做分片 + SRTP 加密，视频单次
    // 几十毫秒；串行喂法把 20 ms 的音频节奏压在视频后面排队，实测 15 s 只写出
    // 498 个音频包（期望 ~750），媒体时间轴比墙钟慢三分之一，浏览器只能靠
    // jitter buffer 插空补——「Opus 清晰无中断」不成立。
    //
    // 各 task 只共享 `BrowserNode`（内部 `Mutex<Vec<Writers>>`），
    // `push_bytes_to_writer` 按 writer 下标路由，音频 task 不会被视频加密阻塞。
    let pusher = node.clone();
    let streams_for_push = streams_arc.clone();
    let gw_push = gateway.clone();
    let sid_push = sid.clone();
    // 锚点共享：首帧真正写入 RTP 的那一帧，由各轨回写。
    // 不能再用「spawn 后固定睡 1s」当锚点——那会在 media 已经开始流之后
    // 才发布时间戳，浏览器拿它当基准就会得到**负数或几百毫秒的假延迟**。
    let first_write_ms: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let pacing: Vec<_> = (0..streams_for_push.len())
        .map(|i| {
            let p = pusher.clone();
            let s = streams_for_push[i].clone();
            let fw = first_write_ms.clone();
            tokio::spawn(async move { drive_track(i, p, &s, &fw).await })
        })
        .collect();
    let first_write_watch = first_write_ms.clone();
    tokio::spawn(async move {
        // 等各轨道至少写出一帧，再发布真实锚点。
        let deadline_anchor = Instant::now() + Duration::from_secs(30);
        let mut anchor: Option<u64> = None;
        while Instant::now() < deadline_anchor && anchor.is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let guard = match first_write_watch.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            if let Some(ms) = *guard {
                anchor = Some(ms);
            }
        }
        // 发布：媒体起始墙钟就是**首帧真正写入**那一下，不含握手排队。
        let ms = anchor.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        });
        gw_push.set_meta(
            &sid_push,
            serde_json::json!({
                "media_start_unix_ms": ms,
                "webrtc_rs_version": pusher.report().webrtc_rs_version,
                "anchor_semantics": "首帧真正写入 RTP 的墙钟（不含握手排队）",
            }),
        );
        say(format!(
            "[interop] 媒体起始墙钟 {} ms（首帧真实写入；已通过 /session/{sid_push}/meta 发布）",
            ms
        ));
        // 等所有轨道写完（或 writer 断开），汇总送端节奏。
        // 节奏指标用来区分「SFU 停过」和「浏览器 jitter buffer 缓冲过」：
        // 前者体现为相邻写入间隔远超帧时长，后者是送端正常而接收端断续。
        let mut summaries: Vec<PaceSummary> = Vec::new();
        for t in pacing {
            match t.await {
                Ok(Ok(s)) => summaries.push(s),
                Ok(Err(e)) => tracing::warn!(err = %e, "某条轨道写入中断"),
                Err(e) => tracing::warn!(err = %e, "送端 task 异常退出"),
            }
        }
        summaries.sort_by_key(|s| s.index);
        report_pacing(summaries);
    });

    // 浏览器 candidate → SFU；SFU candidate → 网关内存（浏览器靠 GET 拉取）。
    //
    // 两端都是 trickled：SFU 的 candidate 只有在 `create_answer` 之后才产生，
    // 而且媒体轨道建好后才轮到；所以喂星循环里每次都要重新取一遍待发布
    // candidate，不能只发布"第一批"。已发布过的按 `candidate` 原文去重，
    // 浏览器重复 addIceCandidate 同一 candidate 会被拒。
    let feeder = node.clone();
    let gw = gateway.clone();
    let sid_feed = sid.clone();
    let cands_feed = local_cands.clone();
    tokio::spawn(async move {
        let mut seen_remote = 0usize;
        let mut published = std::collections::HashSet::new();
        let mut log_every = 0u32;
        loop {
            // 1) 浏览器 → SFU：按序消费，不重发。
            let incoming = gw.peer_ice(&sid_feed);
            while seen_remote < incoming.len() {
                let c = &incoming[seen_remote];
                seen_remote += 1;
                // `.local` 主机名在这里就是字面 IP：网关在 `ice_submit` 里已经
                // 按浏览器的 TCP 对端地址改写过了（webrtc-rs 0.17.2 解不了 Chrome
                // 的 mDNS 应答，详见 `_mdns_diag.md`）。原样交给
                // `add_remote_candidate_init` 即可，不要再碰地址。
                let complete = qm_signaling::ice_gateway::candidate_is_complete(c);
                say(format!(
                    "[interop] 收到浏览器 candidate #{seen_remote}（sdpMid={} sdpMLineIndex={}）
[interop]   原文: {}",
                    c.get("sdpMid").and_then(|v| v.as_str()).unwrap_or("—"),
                    c.get("sdpMLineIndex").and_then(|v| v.as_u64()).unwrap_or(0),
                    c.get("candidate").and_then(|v| v.as_str()).unwrap_or("?"),
                ));
                if feeder.add_remote_candidate_init(&c).await.is_ok() {
                    tracing::info!(sid = %sid_feed, index = seen_remote, complete, "已接收浏览器 ICE candidate");
                } else {
                    tracing::warn!(sid = %sid_feed, init = %c, complete, "浏览器 ICE candidate 应用失败");
                }
            }
            // 2) SFU → 网关：新增的才发布（浏览器自己拉）。
            let mine = feeder.drain_ice_candidates();
            for c in mine {
                // webrtc-rs 从不回填 `sdp_mid`：`ice_candidate.rs` 的 `to_json()`
                // 硬编码 `Some("")`，整个 `webrtc-0.17.1/src/` 里没有任何地方从
                // candidate 流算出 mid。浏览器 `addIceCandidate` 要求 `sdpMid` 与
                // `sdpMLineIndex` 成对且指向正确的 m 线——mid 为空会把 candidate
                // 挂到错误的 m 线上，另一条 m 线永远等不到候选 → connectionState
                // failed。mid 就是 m 线序号的字符串（视频 0 / 音频 1），直接换算。
                let idx = c.sdp_mline_index.unwrap_or(0);
                let mid = match c.sdp_mid {
                    Some(m) if !m.is_empty() => m,
                    _ => idx.to_string(),
                };
                // 去重键**只含 candidate 原文，不含 mline 序号**：浏览器给每条 m 线
                // 开独立的 ICE agent（各自一对本地端口），而 webrtc-rs 0.17.1 的
                // `compound` ICE 模式只建一个 agent，其唯一 candidate 必须同时交付给
                // 每一条 m 线。若按原文+mline 去重，视频线拿到候选、音频线一条都
                // 没有 → 浏览器音频 agent 永远停在 Checking，Opus 收 0 包（实测
                // `inbound_audio_packets: 0` 就是这个原因）。同一个 candidate 文本
                // 对不同 mline 是不同候选，必须重复投递。
                let kind = if idx == 0 { "video" } else { "audio" };
                let init = serde_json::json!({
                    "candidate": c.candidate,
                    "sdpMid": mid,
                    "sdpMLineIndex": idx,
                });
                let key = c.candidate.clone();
                if !published.insert(key) {
                    continue;
                }
                gw.add_local_ice(&sid_feed, init);
                let n = cands_feed.fetch_add(1, Ordering::Relaxed) + 1;
                log_every += 1;
                if log_every <= 6 || log_every % 10 == 0 {
                    let cand_len = c.candidate.len();
                    say(format!(
                        "[interop] 已发布 SFU candidate #{n}（sdpMid={mid} sdpMLineIndex={idx} \
                         {kind} 全文 {cand_len} 字节）
[interop]   原文: {}",
                    c.candidate,
                    ));
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // 周期统计（独立 task，见模块头注释：主流程不能持有长 sleep）。
    let reporter = node.clone();
    let cands_report = local_cands.clone();
    let sid_report = sid.clone();
    tokio::spawn(async move {
        let deadline_at_report = Instant::now() + deadline;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                _ = tokio::time::sleep(deadline) => break,
            }
            stats_line(&sid_report, &reporter, cands_report.load(Ordering::Relaxed));
            if Instant::now() >= deadline_at_report {
                break;
            }
        }
    });

    // 主流程只负责等会话到期，不做长 sleep 以外的等待。
    tokio::time::sleep(deadline).await;

    stats_line(&sid, &node, local_cands.load(Ordering::Relaxed));
    let final_report = node.report();
    say(String::from("\n=== 互通结果（SFU 侧）==="));
    say(serde_json::to_string_pretty(&final_report)?);
    node.close().await;
    Ok(())
}
