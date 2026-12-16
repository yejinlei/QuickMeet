//! 真实 MCU 引擎：把 Hub 收到的各参与者视频 RTP 转发给 ffmpeg，ffmpeg 做
//! 解码 → xstack 合成 → 重编码为单路合成流，Rust 读回合成 RTP 再 `write_rtp`
//! 回给所有订阅者。
//!
//! 链路：
//!   Hub 视频 RTP ──(UDP socket)──▶ ffmpeg `-f rtp -i <in_sdp>`
//!     ──(xstack 合成 + libvpx 重编码)──▶ `-f rtp -sdp_file out.sdp rtp://127.0.0.1:{out_port}`
//!   Rust `UdpSocket` 绑定 {out_port} 读回合成 RTP ──(Packet::unmarshal)──▶
//!     `write_rtp` 到每个订阅者 BrowserNode 的视频 writer。
//!
//! 为什么不用裸 `-i udp://`：ffmpeg 8.0 下 `udp` demuxer 把 RTP 当裸字节流，
//! 报 `Invalid data found`；必须用 `-f rtp`（读 SDP 描述 payload type/clock）。
//! 所以 Rust 侧为每个输入端口生成一个临时 SDP 文件（VP8/PT=96/90000）。
//!
//! 两个由本地实测（ffmpeg 8.0）证实、本模块据此规避的硬约束：
//!
//! 1. **输入端口必须间隔 ≥2**。ffmpeg rtp muxer 发到端口 P 时会 bind P+1 作 RTCP，
//!    若下一个输入端口恰是 P+1 会 `bind failed: -10048`。故端口取 `BASE + i*2`。
//!
//! 2. **xstack 的所有输入必须都有数据**。实测：`xstack=inputs=4` 但只有 1 路有
//!    数据时，输出 0 帧并反复 `Keyframe missing`——ffmpeg 等齐所有输入才产帧。
//!    而参会者是逐个进房的，起步时必然只有 1 路。所以引擎在**占用 slot 数变化时
//!    重建 ffmpeg 进程**：`count==1` 走 `[v0]copy` 直通（无 xstack，不饿死）；
//!    `count>=2` 走 `xstack=inputs={count}`。这样任何时刻 ffmpeg 的输入数都等于
//!    实际有数据的 slot 数。
//!
//! 资源约束（服务器 2 核 / 1.3GB）：默认 Grid2x2（≤4 路）、640x480/15fps、
//! 视频 400k，避免 2 核 CPU 过载。

use std::path::PathBuf;
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use qm_common::error::Result;
use parking_lot::Mutex;
use webrtc::rtp::packet::Packet;
use webrtc::util::{Marshal, Unmarshal};

use crate::mcu::McuLayout;

/// 合成视频的时钟率（VP8）。
const CLOCK_RATE: u32 = 90000;
/// VP8 payload type（webrtc-rs 默认协商值）。
const VP8_PT: u8 = 96;
/// 每路输入 UDP 端口基址（ffmpeg 监听），实际端口 = `BASE + i*2`。
pub const INPUT_PORT_BASE: u16 = 16000;
/// 相邻输入端口间隔（RTCP 占 P+1，见模块文档硬约束 1）。
const INPUT_PORT_STEP: u16 = 2;
/// 合成输出 UDP 端口。
const OUTPUT_PORT: u16 = 16500;

/// 输入 slot 判活窗口：slot 最近收到视频包的时刻在此窗口内才算「活跃」。
///
/// 参会者是逐个进房、也可能中途断线（浏览器 tab 关了但 Hub 侧节点尚未清理）。
/// 若按 `sid.is_some()` 累计计数建图，历史 tab 的 slot 会一直残留，导致
/// `xstack=inputs=4` 而实际只有 2 路有数据 → ffmpeg 等齐所有输入才产帧，
/// 输出停滞（本地实测已复现该饿死形态）。故按活跃度取交集。
const SLOT_ACTIVE_WINDOW_MS: u64 = 3000;

/// 一个输入 slot：某个参与者视频流进入 ffmpeg 的入口。
struct InputSlot {
    /// 参与者 sid（空 = 未占用）。
    sid: Mutex<Option<String>>,
    /// 转发该参与者 RTP 到 ffmpeg 输入的本地 UDP socket。
    sender: UdpSocket,
    /// 端口号（ffmpeg 监听）。
    port: u16,
    /// 该输入收到/转发的包数（观测）。
    sent: Arc<AtomicU32>,
    /// 最近一次收到视频包的 Unix 毫秒（0 = 从未收到）。
    last_seen: Arc<AtomicU64>,
    /// 冷却期内待发的 RTP 字节（ffmpeg 未就绪时暂存，就绪后统一送出）。
    pending: Mutex<std::collections::VecDeque<Vec<u8>>>,
    /// 该输入在**当前探测期**内是否已送出过关键帧。
    ///
    /// ffmpeg `-f rtp`（sdp demuxer）要在探测期收到**关键帧**才能解出流的
    /// 宽高。若探测期首个包是增量帧，ffmpeg 以 `Could not find codec
    /// parameters ... unspecified size` 结束探测并进入无参数读循环，此后
    /// 即使关键帧到达也不会再重新探测——`xstack` 拿不到各输入尺寸，filter
    /// 图 `Error initializing filters`，2 路合成永久停摆（线上已复现）。
    /// 单输入 `[0:v]copy` 不需要尺寸所以能出帧，掩盖了这个问题。
    /// 故探测期内每个 slot 只放行第一个关键帧，增量帧丢弃。
    keyframe_seen: Arc<AtomicBool>,
}

/// 真实 MCU 引擎（ffmpeg 子进程 + RTP 双向转发）。
pub struct McuEngine {
    /// 输入 slot 列表（Grid2x2 → 4 个）。
    slots: Vec<InputSlot>,
    /// ffmpeg 子进程句柄（占用 slot 数变化时重建）。
    process: Mutex<Option<Child>>,
    /// 当前正在运行的 ffmpeg 输入数（= 重建时的占用 slot 数）。
    active_inputs: Mutex<usize>,
    /// 输出 UDP socket（读回合成 RTP，全程复用；字段用于保活绑定）。
    #[allow(dead_code)]
    out_sock: Arc<std::net::UdpSocket>,
    /// 合成输出 SDP 路径（ffmpeg 生成，Rust 无需读它——合成 PT 恒为 96）。
    out_sdp: PathBuf,
    /// 引擎是否还在跑。
    alive: Arc<AtomicBool>,
    /// 合成输出帧数（读回并成功 unmarshal 的包数）。
    output_frames: Arc<AtomicU32>,
    /// 配置快照。
    layout: McuLayout,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    /// ffmpeg 可执行路径。
    ffmpeg: String,
    /// 房间 ID（拼 ffmpeg stderr 日志文件名）。
    room_id: String,
    /// 串行化 `ensure_engine`（feed 线程 / 看护线程可能并发触发重建，
    /// 不加锁会 double-spawn，遗留一个孤儿 ffmpeg）。
    engine_lock: Mutex<()>,
    /// 最近一次 `ensure_engine` 校准时间（Unix 毫秒，防抖 500ms）。
    last_ensure: AtomicU64,
    /// 上一次向 tracing 报「ffmpeg 已退出」的时间（Unix 毫秒，避免刷屏）。
    last_exit_log: AtomicU64,
    /// 当前 ffmpeg 进程 spawn 的 Unix 毫秒时间戳。
    ///
    /// `feed_video` 在 ffmpeg 完成 bind+探测窗口前就把包发过去，包会被内核
    /// 丢弃（无监听者）。ffmpeg 的 `-f rtp` 探测窗口默认很短（本地日志出现
    /// `analyzeduration (0)` 就是证据），关键帧往往在窗口开启前就已发走，
    /// 探测收不到任何数据 → `Connection timed out` + `Could not find codec
    /// parameters` → ffmpeg 退出，引擎永久停摆。因此 spawn 后需短暂"冷却"，
    /// 冷却期内 feed 的包先攒在 slot 的待发队列里，冷却结束再统一送出。
    engine_ready_at: AtomicU64,
    /// 当前 ffmpeg 已绑定的活跃 slot 集合签名（bitmask）。
    ///
    /// 只按 **count** 判断是否重建是错的：slot 索引会因淘汰/复用而移动
    /// （例如参与者先落在 slot 0/1，被淘汰后新参与者落到 2/3），count 相同
    /// 但**哪几个** slot 变了。此时 ffmpeg 仍监听旧端口（`feed_video` 已改发
    /// 新端口），两边错位 → ffmpeg 收不到任何包 → `Connection timed out` +
    /// `Keyframe missing` → 输出 0 帧。线上实测：`slots_sent=[1077,554,0,0]`
    /// （数据在 slot 0/1）而 ffmpeg 监听 `16004/16006`（slot 2/3），count 同为
    /// 2 故 `ensure_engine` 提前返回，永不重建。故用 bitmask 精确判断 slot 集
    /// 合是否变化。
    active_signature: AtomicU64,
    /// ffmpeg 重建次数（每次成功 spawn +1）。
    ///
    /// 重建后 ffmpeg 需要**新鲜关键帧**才能产帧：现有参与者若只发增量帧，
    /// ffmpeg 探测窗口内等不到关键帧会饿死。Hub 的周期报表 task 检测到本计数
    /// 变化时，向各参与者的 PC `write_rtcp(PictureLossIndication)` 请求关键帧。
    rebuild_count: Arc<AtomicU64>,
}

/// ffmpeg spawn 后的"冷却"时长（毫秒）：给 ffmpeg 留足 bind + 探测窗口开启
/// 的时间，避免首包在无监听者时被丢弃。
const ENGINE_READY_DELAY_MS: u64 = 600;

/// MCU 引擎的启动配置。
#[derive(Debug, Clone)]
pub struct McuEngineConfig {
    pub room_id: String,
    pub layout: McuLayout,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    /// ffmpeg 可执行路径（默认 "ffmpeg"）。
    pub ffmpeg: String,
}

impl Default for McuEngineConfig {
    fn default() -> Self {
        Self {
            room_id: "default-room".into(),
            // 服务器 2 核 / 1.3GB：Grid2x2 ≤4 路最稳。
            layout: McuLayout::Grid2x2,
            width: 640,
            height: 480,
            fps: 15,
            video_bitrate_kbps: 400,
            audio_bitrate_kbps: 64,
            ffmpeg: "ffmpeg".into(),
        }
    }
}

impl McuEngine {
    /// 启动 MCU 引擎：创建 UDP sockets、生成输入 SDP 文件、拉起输出读回线程。
    ///
    /// 返回 `(引擎, 输出 channel)`。输出 channel 收到的是 ffmpeg 合成好的
    /// **完整 RTP 包**，调用方直接 `write_rtp` 给订阅者。
    ///
    /// 启动时 **不启动 ffmpeg**：ffmpeg 在第一次有参与者占用 slot 时按需拉起
    /// （`ensure_engine`），所以空房间不占 CPU。
    ///
    /// 不发起任何网络动作到浏览器；只打开本地 UDP 端口。
    pub fn start(config: McuEngineConfig) -> Result<(Arc<Self>, flume::Receiver<Packet>)> {
        let max_inputs = max_inputs_for(config.layout);

        // 1. 创建输入 UDP sockets + SDP 文件（端口间隔 INPUT_PORT_STEP）。
        let mut slots = Vec::with_capacity(max_inputs);
        for i in 0..max_inputs {
            let port = INPUT_PORT_BASE + (i as u16) * INPUT_PORT_STEP;
            let sender = UdpSocket::bind("127.0.0.1:0")
                .map_err(|e| qm_common::error::Error::WebRtc(format!("MCU 输入 socket 创建失败：{e}")))?;
            let _sdp = write_input_sdp(port)?;
            slots.push(InputSlot {
                sid: Mutex::new(None),
                sender,
                port,
                sent: Arc::new(AtomicU32::new(0)),
                last_seen: Arc::new(AtomicU64::new(0)),
                pending: Mutex::new(std::collections::VecDeque::new()),
                keyframe_seen: Arc::new(AtomicBool::new(false)),
            });
        }

        // 2. 输出 UDP socket（std 阻塞，读回合成 RTP）。
        let out_sock = std::net::UdpSocket::bind(format!("127.0.0.1:{OUTPUT_PORT}"))
            .map_err(|e| qm_common::error::Error::WebRtc(format!("MCU 输出 socket 创建失败：{e}")))?;
        let out_sock = Arc::new(out_sock);
        let out_sdp = std::env::temp_dir().join(format!("qm_mcu_out_{}.sdp", config.room_id));

        let alive = Arc::new(AtomicBool::new(true));
        let output_frames = Arc::new(AtomicU32::new(0));
        // 合成 RTP 输出 channel（Hub 消费并 write_rtp 给订阅者）。
        let (out_tx, out_rx) = flume::unbounded::<Packet>();

        // 3. 输出读回线程（std 阻塞 + 读超时轮询 alive；全程复用 out_sock，
        //    引擎重建时不影响它——ffmpeg 每次重建都写同一个 OUTPUT_PORT）。
        let alive_task = alive.clone();
        let frames_task = output_frames.clone();
        let rx_task = out_sock.clone();
        std::thread::Builder::new()
            .name("qm-mcu-out".into())
            .spawn(move || {
                let _ = rx_task.set_read_timeout(Some(Duration::from_millis(200)));
                let mut buf = vec![0u8; 4000];
                loop {
                    match rx_task.recv_from(&mut buf) {
                        Ok((n, _)) => {
                            if n == 0 {
                                continue;
                            }
                            // ffmpeg rtp muxer 单包发送，每个 UDP 包里就是 1 个 RTP 包。
                            // `unmarshal` 要求 `B: Buf`，而 `Buf` 只对 `&[u8]` 实现，
                            // 所以传 `&mut &buf[..n]`（可变引用指向切片）。
                            let mut wire = &buf[..n];
                            if let Ok(pkt) = Packet::unmarshal(&mut wire) {
                                frames_task.fetch_add(1, Ordering::Relaxed);
                                if out_tx.send(pkt).is_err() {
                                    break; // 消费端退出
                                }
                            }
                        }
                        Err(_) => {
                            // 超时或 socket 出错：查 alive。
                            if !alive_task.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|e| {
                qm_common::error::Error::WebRtc(format!("MCU 输出读回线程启动失败：{e}"))
            })?;

        let engine = Arc::new(Self {
            slots,
            process: Mutex::new(None),
            active_inputs: Mutex::new(0),
            out_sock,
            out_sdp,
            alive,
            output_frames,
            layout: config.layout,
            width: config.width,
            height: config.height,
            fps: config.fps,
            bitrate_kbps: config.video_bitrate_kbps,
            ffmpeg: config.ffmpeg,
            room_id: config.room_id,
            engine_lock: Mutex::new(()),
            last_ensure: AtomicU64::new(0),
            last_exit_log: AtomicU64::new(0),
            engine_ready_at: AtomicU64::new(0),
            active_signature: AtomicU64::new(0),
            rebuild_count: Arc::new(AtomicU64::new(0)),
        });

        // 4. ffmpeg 进程看护线程：检测到子进程已退出（非本次主动 kill）时，
        //    重置 `active_inputs=0` 并触发 `ensure_engine` 重建——否则 ffmpeg
        //    因输入断流/异常退死后，`occupied()` 仍等于 `active_inputs`，
        //    `ensure_engine` 永远提前返回，合成流永久停摆（浏览器收不到视频）。
        let reaper = engine.clone();
        std::thread::Builder::new()
            .name("qm-mcu-reaper".into())
            .spawn(move || {
                loop {
                    if !reaper.alive.load(Ordering::Relaxed) {
                        break;
                    }
                    let dead = {
                        let mut g = reaper.process.lock();
                        match g.as_mut() {
                            Some(c) => match c.try_wait() {
                                Ok(Some(_)) => true, // 已退出（含被 kill）
                                Ok(None) => false,    // 仍在跑
                                Err(_) => true,       // try_wait 出错，按已死处理
                            },
                            None => false, // 无进程（count==0 或首次）不归 reaper 管
                        }
                    };
                    if dead {
                        let count = reaper.occupied();
                        // 主动 kill 时也会走到这，但 count==0 时 ensure_engine 会
                        // 把 active_inputs 清 0，无副作用；count>0 且进程死了才是
                        // 真异常——重置 active_inputs + signature 强制重建。
                        *reaper.active_inputs.lock() = 0;
                        reaper.active_signature.store(0, Ordering::Relaxed);
                        reaper.ensure_engine();
                        let now = now_ms();
                        let prev = reaper.last_exit_log.fetch_max(now, Ordering::Relaxed);
                        if now.saturating_sub(prev) > 3000 {
                            tracing::warn!(inputs = count, "MCU ffmpeg 进程已退出，看护线程已触发重建");
                        }
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
            .map_err(|e| {
                qm_common::error::Error::WebRtc(format!("MCU 看护线程启动失败：{e}"))
            })?;

        // 5. 空闲/静默 slot 占位帧喂料线程（seamless_placeholder）：
        //    当 ffmpeg 正在以多路 xstack 运行时，若某活跃 slot 暂时未收到真实包
        //    （例如参会者切后台、短时丢包或刚离房），以 2fps 向该 slot 持续喂入
        //    标准 VP8 关键帧（来自内置 codec_assets），防止 ffmpeg xstack 饿死或
        //    因单路超时退出，大幅减少进退房与网络抖动时的重建断流。
        let feeder = engine.clone();
        std::thread::Builder::new()
            .name("qm-mcu-placeholder".into())
            .spawn(move || {
                let sample_vp8 = crate::peer_connection::codec_assets::vp8_frame(0);
                let mut seq: u16 = 1;
                let mut ts: u32 = 90_000;
                while feeder.alive.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                    let active_sig = feeder.active_signature.load(Ordering::Relaxed);
                    if active_sig == 0 {
                        continue;
                    }
                    let now = now_ms();
                    for (i, slot) in feeder.slots.iter().enumerate() {
                        if (active_sig & (1u64 << i)) == 0 {
                            continue;
                        }
                        let last = slot.last_seen.load(Ordering::Relaxed);
                        // 超过 900ms 没有真实视频包，补发一帧占位 VP8 关键帧保活 xstack
                        if last == 0 || now.saturating_sub(last) >= 900 {
                            let mut vp8_payload = Vec::with_capacity(1 + sample_vp8.len());
                            vp8_payload.push(0x10); // VP8 payload descriptor: S=1 (start of partition)
                            vp8_payload.extend_from_slice(&sample_vp8);
                            let pkt = Packet {
                                header: webrtc::rtp::header::Header {
                                    version: 2,
                                    marker: true,
                                    payload_type: VP8_PT,
                                    sequence_number: seq,
                                    timestamp: ts,
                                    ssrc: 0x514D_0000 + i as u32,
                                    ..Default::default()
                                },
                                payload: bytes::Bytes::from(vp8_payload),
                            };
                            seq = seq.wrapping_add(1);
                            ts = ts.wrapping_add(45_000);
                            let mut buf = vec![0u8; 2000];
                            if let Ok(n) = pkt.marshal_to(&mut buf) {
                                if n > 0 {
                                    let _ = slot.sender.send_to(&buf[..n], ("127.0.0.1", slot.port));
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Ok((engine, out_rx))
    }

    /// 当前**活跃** slot 的索引列表（按索引升序）。
    ///
    /// 只统计 `SLOT_ACTIVE_WINDOW_MS` 内收到过视频包的 slot。已占用但静默的
    /// slot（浏览器 tab 关了、节点未清理）不计入——否则 ffmpeg 会按累计数建图，
    /// xstack 等不到那些路的数据而停帧。
    ///
    /// 注意：**返回的是 slot 索引，不是连续区间**。历史 tab 泄漏的 slot 0/1
    /// 会被排除，活跃的 slot 可能落在 2/3 —— `build_ffmpeg_args` 必须用这个
    /// 列表按索引取端口，而不是 `slots[0..count]`（那会拿错端口，ffmpeg 监听
    /// 的端口与 `feed_video` 实际发送的端口错位，tcpdump 抓到 0 包）。
    fn active_slot_indices(&self) -> Vec<usize> {
        let now = now_ms();
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.sid.lock().is_some() && now.saturating_sub(s.last_seen.load(Ordering::Relaxed)) <= SLOT_ACTIVE_WINDOW_MS
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 当前**活跃**的 slot 数（= 正在送视频流的参与人数）。
    fn occupied(&self) -> usize {
        self.active_slot_indices().len()
    }

    /// 给指定参与者分配一个输入 slot（首次见到其视频包时）。
    ///
    /// 若占用 slot 数因此变化，则按需重建 ffmpeg 图（`count==1` 直通、`>=2` xstack）。
    /// 返回该参与者占用的 slot 索引；无空闲 slot 时返回 None（参与者被丢帧）。
    ///
    /// 复用/回收策略：先找**空槽**；没有空槽时，把**最久未收到包**的已占用
    /// slot 淘汰给新参与者（防止历史 tab 泄漏的静默 slot 永久占位，导致
    /// 新参与者拿不到 slot 而丢帧）。
    pub fn assign_slot(&self, sid: &str) -> Option<usize> {
        // 已分配过就返回原 slot（幂等）。
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.sid.lock().as_deref() == Some(sid) {
                return Some(i);
            }
        }
        // 找空槽。
        for (i, slot) in self.slots.iter().enumerate() {
            let mut g = slot.sid.lock();
            if g.is_none() {
                *g = Some(sid.to_string());
                slot.last_seen.store(now_ms(), Ordering::Relaxed);
                drop(g);
                self.ensure_engine();
                return Some(i);
            }
        }
        // 没有空槽：淘汰最久未活跃的 slot（静默窗口之外的）。
        let now = now_ms();
        let mut oldest: Option<(usize, u64)> = None;
        for (i, slot) in self.slots.iter().enumerate() {
            let seen = slot.last_seen.load(Ordering::Relaxed);
            if seen == 0 || now.saturating_sub(seen) > SLOT_ACTIVE_WINDOW_MS {
                if oldest.map_or(true, |(_, old)| seen < old) {
                    oldest = Some((i, seen));
                }
            }
        }
        if let Some((i, _)) = oldest {
            let mut g = self.slots[i].sid.lock();
            *g = Some(sid.to_string());
            self.slots[i].last_seen.store(now_ms(), Ordering::Relaxed);
            drop(g);
            self.ensure_engine();
            return Some(i);
        }
        None
    }

    /// 获取某参与者已占用的 slot；若首次见到该 sid 则分配一个。
    ///
    /// 幂等：同一 sid 多次调用返回同一个 slot，不会重复占位。
    pub fn slot_for(&self, sid: &str) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.sid.lock().as_deref() == Some(sid) {
                return Some(i);
            }
        }
        self.assign_slot(sid)
    }

    /// 释放某参与者的 slot（离房时调用）。
    ///
    /// 占用数变化后重建 ffmpeg 图；无参与者时停掉 ffmpeg 进程（空房间不占 CPU）。
    pub fn release_slot(&self, sid: &str) {
        for slot in &self.slots {
            if slot.sid.lock().as_deref() == Some(sid) {
                *slot.sid.lock() = None;
                break;
            }
        }
        self.ensure_engine();
    }

    /// 确保 ffmpeg 进程与当前占用 slot 数匹配；不匹配则重建。
    ///
    /// `count==0`：无参与者，停掉 ffmpeg（下次有人来再拉起）。
    /// `count==1`：`[v0]copy` 直通（xstack 在输入不全时会饿死，见模块文档约束 2）。
    /// `count>=2`：`xstack=inputs={count}` 合成。
    ///
    /// 用 [`Self::engine_lock`] 串行化：feed 线程（`feed_video` 周期校准）与
    /// 看护线程可能并发触发，不加锁会 double-spawn 出孤儿 ffmpeg 进程。
    fn ensure_engine(&self) {
        let _guard = self.engine_lock.lock();
        // 进程存在但已退出：重置 active_inputs 强制重建（否则 `count==cur`
        // 永远提前返回，合成流永久停摆）。
        {
            let mut g = self.process.lock();
            let dead = match g.as_mut() {
                Some(c) => matches!(c.try_wait(), Ok(Some(_)) | Err(_)),
                None => false,
            };
            if dead {
                *g = None;
                *self.active_inputs.lock() = 0;
                self.active_signature.store(0, Ordering::Relaxed);
                tracing::warn!("MCU ffmpeg 进程已退出，重置 active_inputs 待重建");
            }
        }

        // 一次性取活跃 slot 列表，供 guard、count、build 共用同一快照——
        // 若分三次取，slot 集合可能在中间变化，导致 build 的端口与 guard 判断
        // 不一致（ffmpeg 监听旧端口，feed_video 发新端口）。
        let active = self.active_slot_indices();
        let count = active.len();
        let sig = active
            .iter()
            .fold(0u64, |acc, &i| acc | (1u64 << i));
        let cur = *self.active_inputs.lock();
        let cur_sig = self.active_signature.load(Ordering::Relaxed);
        if count == cur && sig == cur_sig {
            return; // 已匹配（含「都没进程且 count=0」的初始态）
        }
        if count == 0 {
            if let Some(mut p) = self.process.lock().take() {
                let _ = p.kill();
            }
            *self.active_inputs.lock() = 0;
            self.active_signature.store(0, Ordering::Relaxed);
            return;
        }
        // 停掉旧进程，再按新输入数重建。
        if let Some(mut p) = self.process.lock().take() {
            let _ = p.kill();
        }
        let args = self.build_ffmpeg_args(&active);
        let err_path = self.engine_log_path();
        // stderr 重定向到文件，而不是 `Stdio::piped()`：piped 且无人读取时，
        // 管道写满（64KB）会让 ffmpeg 卡在写 stderr 上，整条合成管线停摆。
        let err = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&err_path);
        let child = match err {
            Ok(f) => Command::new(&self.ffmpeg)
                .args(&args)
                .stdout(Stdio::null())
                .stderr(Stdio::from(f))
                .spawn(),
            Err(e) => {
                tracing::warn!(err = %e, "MCU ffmpeg stderr 日志文件打开失败");
                Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
            }
        };
        match child {
            Ok(c) => {
                *self.active_inputs.lock() = count;
                *self.process.lock() = Some(c);
                self.active_signature.store(sig, Ordering::Relaxed);
                self.rebuild_count.fetch_add(1, Ordering::Relaxed);
                // 新 ffmpeg 进程 = 新的探测期。清掉每个 slot 的「已送关键帧」
                // 标记，确保新进程在每个输入上看到的**第一个包就是关键帧**
                // （见 `feed_video` 的探测期闸门）。
                for slot in &self.slots {
                    slot.keyframe_seen.store(false, Ordering::Relaxed);
                }
                // 记下 spawn 时刻：feed_video 在冷却期内攒包，冷却后统一送，
                // 避免首包在 ffmpeg bind+探测窗口开启前被丢弃。
                self.engine_ready_at.store(now_ms() + ENGINE_READY_DELAY_MS, Ordering::Relaxed);
                tracing::info!(inputs = count, log = %err_path.display(), "MCU 引擎已重建（按当前参与人数）");
            }
            Err(e) => {
                tracing::warn!(err = %e, "MCU ffmpeg 重建失败");
                // spawn 失败时 process 置为 None，但 active_inputs 仍保留旧
                // count → 下次 ensure_engine 因 count==cur 提前返回，永不重试。
                // 清零并清 signature，强制下次 feed_video 再触发重建。
                *self.active_inputs.lock() = 0;
                self.active_signature.store(0, Ordering::Relaxed);
            }
        }
    }

    /// ffmpeg 的 stderr 落盘路径（每次重建前清空，便于排查引擎为何退出）。
    fn engine_log_path(&self) -> PathBuf {
        std::env::temp_dir().join(format!("qm_mcu_ffmpeg_{}.log", self.room_id_safe()))
    }

    /// 房间 ID 的文件名安全化（只留字母数字与 `_`）。
    fn room_id_safe(&self) -> String {
        self.room_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect()
    }

    /// 按当前占用 slot 组装完整 ffmpeg 命令行。
    ///
    /// 输入取自**实际活跃的 slot 索引列表** `active`（由调用方传入，保证与
    /// `ensure_engine` 的 guard 判断、count 用同一快照），而不是 `slots[0..count]`：
    /// 历史 tab 泄漏会让活跃 slot 落在高索引，若按连续区间取端口，ffmpeg 监听
    /// 的端口与 `feed_video` 发送的端口错位，所有包落空。
    /// ffmpeg 输入数与有数据数严格相等，xstack 不会饿死。
    fn build_ffmpeg_args(&self, active: &[usize]) -> Vec<String> {
        let idxs: &[usize] = active;

        let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "warning".into()];

        // 读超时：ffmpeg `-f rtp`（sdp demuxer）在收不到预期 PT 的包时默认无限
        // 等待。给一个较大的读超时（30s）：覆盖「重建 → Hub 发 PLI → 浏览器
        // 回关键帧」的往返，**不要设太短**——若短于 PLI 关键帧到达时间，
        // ffmpeg 会提前超时退出，看护线程重建又等不到关键帧，死循环。
        // **不要加 `-analyzeduration/-probesize`**：实测把探测窗口拉长到
        // 5s/2MB 会让 ffmpeg 在探测期间就吃掉关键帧，读循环再无
        // `Keyframe missing` 可用 → 输出 0 帧（`_repro_pt3` 已证实：默认探测
        // 时长下 49 包读入 / 47 帧解码 / 0 错误）。
        args.push("-rw_timeout".into());
        args.push("30000000".into());

        // 每个 `-i` 前单独放一次 `-protocol_whitelist`：ffmpeg 8.0 里该选项只
        // 作用于紧随其后的那一个 `-i`（SDP 输入走 `file` 协议，必须放行）。
        for &si in idxs {
            args.push("-protocol_whitelist".into());
            args.push("file,crypto,udp,rtp".into());
            // `-i {sdp}`：SDP 文件描述 PT/clock，RTP 数据从该端口读入。
            let path = std::env::temp_dir().join(format!("qm_mcu_in_{}.sdp", self.slots[si].port));
            args.push("-i".into());
            args.push(path.to_string_lossy().to_string());
        }

        // filter_complex：单路直通，多路 xstack 合成。
        let fc = self.filter_complex(idxs);
        args.push("-filter_complex".into());
        args.push(fc);
        args.push("-map".into());
        args.push("[vout]".into());
        args.extend_from_slice(&[
            "-c:v".into(), "libvpx".into(),
            "-deadline".into(), "realtime".into(),
            "-cpu-used".into(), "8".into(),
            "-r".into(), self.fps.to_string(),
            "-b:v".into(), format!("{}k", self.bitrate_kbps),
            "-g".into(), "15".into(),
            "-f".into(), "rtp".into(),
            "-sdp_file".into(), self.out_sdp.to_string_lossy().to_string(),
            format!("rtp://127.0.0.1:{OUTPUT_PORT}"),
        ]);
        args
    }

    /// 生成 `filter_complex`：`count==1` 直通，`>=2` 按布局 xstack。
    ///
    /// `idxs` 是活跃 slot 索引列表，`[i:v]` 的 i 是它在**列表内**的下标（ffmpeg
    /// 输入顺序），不是全局 slot 索引——`build_ffmpeg_args` 按同一列表加 `-i`，
    /// 两边必须对齐。
    fn filter_complex(&self, idxs: &[usize]) -> String {
        let count = idxs.len();
        if count == 1 {
            // 单参与者：xstack=inputs=1 在 ffmpeg 8.0 非法，且 inputs>1 而只有
            // 1 路有数据会饿死（实测）。直接 copy 原样重编码转发。
            return "[0:v]copy[vout]".to_string();
        }

        let (tile_w, tile_h) = match self.layout {
            McuLayout::SideBySide => (self.width / 2, self.height),
            McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => (self.width / 2, self.height / 2),
            McuLayout::Grid3x3 => (self.width / 3, self.height / 3),
        };
        let mut parts: Vec<String> = Vec::new();
        for i in 0..count {
            parts.push(format!(
                "[{i}:v]scale={tile_w}:{tile_h}:force_original_aspect_ratio=decrease,pad={tile_w}:{tile_h}:(ow-iw)/2:(oh-ih)/2[v{i}]"
            ));
        }
        let v_inputs: String = (0..count).map(|i| format!("[v{i}]")).collect();
        let layout_str = self.layout_string(count);
        parts.push(format!("{v_inputs}xstack=inputs={count}:layout={layout_str}[vout]"));
        parts.join(";")
    }

    /// xstack 的 `layout` 字符串（取前 `count` 个坐标）。
    fn layout_string(&self, count: usize) -> String {
        match self.layout {
            McuLayout::SideBySide => ["0_0", "w0_0"][..count].join("|"),
            McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => {
                ["0_0", "w0_0", "0_h0", "w0_h0"][..count].join("|")
            }
            McuLayout::Grid3x3 => {
                let coords = [
                    "0_0", "w0_0", "w0+w1_0", "0_h0", "w0_h0", "w0+w1_h0",
                    "0_h0+h3", "w0_h0+h3", "w0+w1_h0+h3",
                ];
                coords[..count].join("|")
            }
        }
    }

    /// 把某参与者的视频 RTP 包转发到其输入 slot 对应的 ffmpeg UDP 端口。
    ///
    /// `slot_idx` 来自 [`Self::assign_slot`] / [`Self::slot_for`]。返回是否成功发送。
    pub fn feed_video(&self, slot_idx: usize, packet: &Packet) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        // ffmpeg rtp demuxer 期望的就是单个 RTP 包（含 header）。
        let mut buf = vec![0u8; 2000];
        // 关键：把 PT 重写为 SDP 声明的 VP8_PT(96)。浏览器协商出的 VP8 实际
        // payload type 不一定是 96（由 SDP m-line 顺序分配，常见 96/100/111），
        // 而 `-f rtp -i <sdp>` 只认 SDP 里 `a=rtpmap:{VP8_PT}` 声明的那个 PT。
        // 若原样转发浏览器包，ffmpeg 会因 PT 不匹配丢弃所有包，永远等不到
        // 关键帧 → `Could not find codec parameters` + `Connection timed out`
        // （本地实测已复现：引擎 0 输出帧，浏览器收不到合成视频）。
        let mut pkt = packet.clone();
        pkt.header.payload_type = VP8_PT;
        let n = pkt.marshal_to(&mut buf).unwrap_or(0);
        if n == 0 {
            return false;
        }
        // 探测期闸门：ffmpeg `-f rtp`（sdp demuxer）要在**探测期内收到关键帧**
        // 才能解出流的宽高。若首个包是增量帧，探测以 `Could not find codec
        // parameters ... unspecified size` 结束（该结论在探测期结束后不可逆），
        // xstack 拿不到尺寸 → `Error initializing filters` → 2 路合成永久停摆。
        // 单输入 `[0:v]copy` 不需要尺寸所以能出帧，掩盖了此问题。
        // 故**每个 slot 在探测期只放行第一个关键帧，之前的增量帧全部丢弃**，
        // 保证 ffmpeg 在每个输入上看到的第一个包必是关键帧。
        // 关键帧何时到达？重建后 Hub 周期报表 task 检测到 `rebuild_count` 变化
        // 会发 PLI（浏览器每 PLI 回一个关键帧），RTT+编码约 1~2s 后到达——
        // 期间 feed 到的增量帧全部被闸门丢弃，关键帧一到即放行。
        let is_keyframe = vp8_is_keyframe(&pkt.payload);

        let ready_at = self.engine_ready_at.load(Ordering::Relaxed);
        if ready_at != 0 {
            let now = now_ms();
            if now < ready_at {
                // 冷却期（ffmpeg 还没 bind 完成，直接 send_to 会被内核丢弃）。
                let mut q = slot.pending.lock();
                if slot.keyframe_seen.load(Ordering::Relaxed) {
                    // 已拿到关键帧：后续包（含增量）正常入队，冷却结束后按序送。
                    if q.len() < 4096 {
                        q.push_back(buf[..n].to_vec());
                    }
                } else if is_keyframe {
                    // 关键帧到了：清掉可能残留的旧增量，只留这个关键帧。
                    q.clear();
                    q.push_back(buf[..n].to_vec());
                    slot.keyframe_seen.store(true, Ordering::Relaxed);
                }
                // else: 还没关键帧且这是增量帧 → 丢弃（探测期闸门）。
                slot.last_seen.store(now, Ordering::Relaxed);
                return true; // 已入队/已丢，视为投递成功
            }
            // 冷却已结束：先冲刷待发队列（首包必是关键帧，见入队逻辑），再发当前包。
            let mut q = slot.pending.lock();
            while let Some(pb) = q.pop_front() {
                let _ = slot.sender.send_to(&pb, format!("127.0.0.1:{}", slot.port));
                slot.sent.fetch_add(1, Ordering::Relaxed);
            }
            drop(q);
        }
        // 冷却结束后的直发路径：若探测期还没满足（keyframe_seen=false），
        // 只放行关键帧，增量帧继续丢弃，直到第一个关键帧送出去。
        if !slot.keyframe_seen.load(Ordering::Relaxed) {
            if !is_keyframe {
                slot.last_seen.store(now_ms(), Ordering::Relaxed);
                return true; // 增量帧，丢弃（探测期闸门）
            }
            slot.keyframe_seen.store(true, Ordering::Relaxed);
        }
        match slot.sender.send_to(&buf[..n], format!("127.0.0.1:{}", slot.port)) {
            Ok(_) => {
                slot.sent.fetch_add(1, Ordering::Relaxed);
                slot.last_seen.store(now_ms(), Ordering::Relaxed);
                // 参与度可能已在两次 feed 之间变化（有人进房/断流），
                // 周期性校准 ffmpeg 图；内部有去重，不会反复重建。
                let now = now_ms();
                let prev = self.last_ensure.fetch_max(now, Ordering::Relaxed);
                if now.saturating_sub(prev) > 500 {
                    self.ensure_engine();
                }
                true
            }
            Err(_) => false,
        }
    }

    /// 当前引擎的输出统计。
    pub fn output_frames(&self) -> u32 {
        self.output_frames.load(Ordering::Relaxed)
    }

    /// 某个输入 slot 已转发的包数（观测）。
    pub fn slot_sent(&self, idx: usize) -> u32 {
        self.slots
            .get(idx)
            .map(|s| s.sent.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 当前已占用的 slot 数（参与人数）。
    pub fn participant_count(&self) -> usize {
        self.occupied()
    }

    /// 当前 ffmpeg 的输入数（= 最近一次重建时的参与人数）。
    pub fn active_inputs(&self) -> usize {
        *self.active_inputs.lock()
    }

    /// 活跃 slot 集合的 bitmask 签名（仅观测用，打日志）。
    pub fn active_slot_signature(&self) -> u64 {
        self.active_signature.load(Ordering::Relaxed)
    }

    /// ffmpeg 重建次数（每次成功 spawn +1）。
    ///
    /// 调用方（Hub 周期报表 task）检测到它变化时，应向各参与者 PC 发送
    /// `PictureLossIndication` 请求关键帧——重建后 ffmpeg 需要新鲜关键帧才能
    /// 产帧，否则探测窗口内只有增量帧会饿死。
    pub fn rebuild_count(&self) -> u64 {
        self.rebuild_count.load(Ordering::Relaxed)
    }

    /// 输入 slot 总数（= 布局允许的最大参与人数，供上层逐 slot 打统计）。
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// 停止引擎：杀掉 ffmpeg、关闭输出读回线程。
    pub fn stop(&self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(mut p) = self.process.lock().take() {
            let _ = p.kill();
        }
    }
}

impl Drop for McuEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 布局对应的最大输入数。
fn max_inputs_for(layout: McuLayout) -> usize {
    match layout {
        McuLayout::SideBySide => 2,
        McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => 4,
        McuLayout::Grid3x3 => 9,
    }
}

/// 当前 Unix 毫秒（用于 slot 活跃度判活）。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 判断 VP8 载荷是否为**关键帧**。
///
/// VP8 payload 首字节的 bit0 是 P 位：`0` = 关键帧（key frame），
/// `1` = 增量帧（delta frame，依赖前一个关键帧）。见 RFC 7741 §4。
///
/// 用途：[`InputSlot::keyframe_seen` 探测期闸门]——ffmpeg `-f rtp` 要在
/// 探测期收到关键帧才能解出宽高，增量帧必须丢弃（见 [`McuEngine::feed_video`]）。
/// 载荷为空（padding-only 或解析失败）时按关键帧处理，宁可放过不误丢流。
fn vp8_is_keyframe(payload: &[u8]) -> bool {
    match payload.first() {
        None => true,
        Some(&b) => b & 0x01 == 0,
    }
}

/// 为一个输入端口生成 VP8 RTP 输入 SDP 文件，返回文件路径。
fn write_input_sdp(port: u16) -> Result<PathBuf> {
    // 注意：每行必须顶格（无缩进），且用 CRLF 行尾 —— ffmpeg 的 sdp demuxer
    // 对 m-line 前的空白敏感，payload type 解析失败会回退到默认 PT=60，导致
    // 所有 PT=96 的 RTP 包被过滤（`RTP: PT=60: bad cseq` + `Keyframe missing`）。
    let sdp = format!(
        "v=0\r\n\
         o=- 0 0 IN IP4 127.0.0.1\r\n\
         s=QM-MCU-Input\r\n\
         c=IN IP4 127.0.0.1\r\n\
         t=0 0\r\n\
         m=video {port} RTP/AVP {VP8_PT}\r\n\
         a=rtpmap:{VP8_PT} VP8/{CLOCK_RATE}\r\n\
         a=fmtp:{VP8_PT} profile-level-id=0\r\n"
    );
    let path = std::env::temp_dir().join(format!("qm_mcu_in_{port}.sdp"));
    std::fs::write(&path, sdp)
        .map_err(|e| qm_common::error::Error::WebRtc(format!("MCU 输入 SDP 写入失败：{e}")))?;
    Ok(path)
}
