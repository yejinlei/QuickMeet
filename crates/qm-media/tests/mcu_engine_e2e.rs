//! MCU 引擎端到端闭环验证（需要本机 ffmpeg）。
//!
//! 链路：先 `slot_for("tester")` 占用 slot 0（此时占用数 = 1，引擎按**单路直通**
//! 拉起 ffmpeg，不用 xstack——xstack 在输入不全时会饿死），生成器 ffmpeg 用
//! `testsrc` 造一路 640x480 VP8 RTP 流发到 slot 0 的输入端口（127.0.0.1:16000），
//! 引擎 ffmpeg 从 16000 读入 → 重编码 → 输出到 16500。本测试从 `out_rx` channel
//! 读回合成 RTP，断言有帧。
//!
//! 环境变量 `QM_FFMPEG` 可指定 ffmpeg 路径；不设则用 PATH。
//! `--ignored` 标记：需要 ffmpeg，CI 默认跳过。
#![cfg(feature = "webrtc")]

use std::time::Duration;

use qm_media::mcu::McuLayout;
use qm_media::mcu_engine::{INPUT_PORT_BASE, McuEngine, McuEngineConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要本机 ffmpeg（`cargo test -- --ignored -- --nocapture` 手动跑）"]
async fn mcu_engine_produces_frames() {
    let ffmpeg = std::env::var("QM_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());

    // 1. 启动引擎（Grid2x2，slot 0 端口 = INPUT_PORT_BASE）。
    let cfg = McuEngineConfig {
        room_id: "e2e-test".into(),
        layout: McuLayout::Grid2x2,
        width: 640,
        height: 480,
        fps: 15,
        video_bitrate_kbps: 200,
        audio_bitrate_kbps: 0,
        ffmpeg: ffmpeg.clone(),
    };
    let (engine, out_rx) = McuEngine::start(cfg).expect("引擎启动失败");

    // 2. 占用 slot 0 —— 占用数变为 1，触发引擎按单路直通拉起 ffmpeg。
    let _slot0 = engine.slot_for("tester").expect("应能分配到 slot 0");

    let in_port = INPUT_PORT_BASE;

    // 3. 生成器：testsrc → VP8 → RTP 到 slot 0 端口。
    //    `-f rtp -sdp_file` 输出 SDP 后开始发送；生成器的 SDP 写到临时目录。
    let tmp = std::env::temp_dir().join("qm_mcu_e2e");
    let _ = std::fs::create_dir_all(&tmp);
    let gen_sdp = tmp.join("gen.sdp");
    let mut gen = std::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner", "-loglevel", "error",
            "-re", "-f", "lavfi", "-i", "testsrc=size=640x480:rate=15",
            "-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8",
            "-g", "15", "-b:v", "200k",
            "-f", "rtp", "-sdp_file", &gen_sdp.to_string_lossy(),
            &format!("rtp://127.0.0.1:{in_port}"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("生成器 ffmpeg 启动失败");

    // 4. 等引擎出合成帧（ffmpeg 冷启动 + 首关键帧需要一点时间）。
    let mut got = 0u32;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), out_rx.recv_async()).await {
            Ok(Ok(_pkt)) => {
                got += 1;
                if got >= 10 {
                    break;
                }
            }
            Ok(Err(_)) => break,
            Err(_) => continue,
        }
    }

    let out_frames = engine.output_frames();
    let _ = gen.kill();
    engine.stop();

    println!(
        "MCU 闭环：合成输出 {} 帧（引擎计数 {}），slot0 已喂 {} 包",
        got,
        out_frames,
        engine.slot_sent(0),
    );
    assert!(
        got >= 5,
        "引擎应稳定输出合成帧，实际只收到 {got} 帧（output_frames={out_frames}）"
    );
}
