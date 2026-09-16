//! 真实编解码码流资产（YEJ-110 验收标准 2 / 3 的 SFU 侧喂料）。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::peer_connection::{MediaStream, StreamConfig};

/// `[len:4LE][payload]` 逐帧排列的裸码流，编译期打进二进制。
///
/// 由 `tools/gen_media_assets.py` 用 ffmpeg（libvpx / libx264 / libopus）生成，
/// 生成物已入库，CI 不需要 ffmpeg。
static VP8_FRAMES: OnceLock<Arc<Vec<Vec<u8>>>> = OnceLock::new();
static H264_FRAMES: OnceLock<Arc<Vec<Vec<u8>>>> = OnceLock::new();
static OPUS_PACKETS: OnceLock<Arc<Vec<Vec<u8>>>> = OnceLock::new();

/// 资产帧率：`tools/gen_media_assets.py` 里 `FPS = 15`。
const ASSET_FPS: u64 = 15;

/// 把 `[len:4LE][payload]` 序列解成一帧一份的字节列表。
fn load(blob: &'static [u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut off = 0;
    while off + 4 <= blob.len() {
        let n = u32::from_le_bytes(blob[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if n == 0 || off + n > blob.len() {
            panic!(
                "码流资产格式错：第 {} 帧 len={n}，剩余 {} 字节",
                out.len() + 1,
                blob.len() - off
            );
        }
        out.push(blob[off..off + n].to_vec());
        off += n;
    }
    if off != blob.len() {
        panic!(
            "码流资产尾部残留 {} 字节（不是完整的 len 前缀）",
            blob.len() - off
        );
    }
    out
}

fn vp8_frames() -> &'static Arc<Vec<Vec<u8>>> {
    VP8_FRAMES.get_or_init(|| Arc::new(load(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/vp8.bin"
    )))))

}

fn h264_frames() -> &'static Arc<Vec<Vec<u8>>> {
    H264_FRAMES.get_or_init(|| Arc::new(load(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/h264.bin"
    )))))

}

fn opus_packets() -> &'static Arc<Vec<Vec<u8>>> {
    OPUS_PACKETS.get_or_init(|| Arc::new(load(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/opus.bin"
    )))))

}

/// 校验一份 VP8 码流：每一帧必须是关键帧（首字节 bit4 = 0x10）。
///
/// demo 循环回喂这份资产，任何一帧都要能独立解码——有 P 帧的话，
/// 循环到第二圈时参考帧已经不在了，浏览器会解码失败。
pub fn validate_vp8(frames: &[Vec<u8>]) -> Result<usize, String> {
    if frames.is_empty() {
        return Err("VP8 资产为空".into());
    }
    for (i, f) in frames.iter().enumerate() {
        let Some(&first) = f.first() else {
            return Err(format!("VP8 第 {i} 帧为空"));
        };
        if first & 0x10 == 0 {
            return Err(format!(
                "VP8 第 {i} 帧不是关键帧（首字节 0x{first:02x}），循环回喂会丢参考帧"
            ));
        }
    }
    Ok(frames.len())
}

/// 校验一份 H.264 码流：每一组必须含 IDR（NALU type 5）。
///
/// 同 VP8——循环回喂要求每组独立可解码。
pub fn validate_h264(groups: &[Vec<u8>]) -> Result<usize, String> {
    if groups.is_empty() {
        return Err("H.264 资产为空".into());
    }
    for (i, g) in groups.iter().enumerate() {
        let types = nalu_types(g);
        if !types.contains(&5) {
            return Err(format!(
                "H.264 第 {i} 组不含 IDR（NALU 类型 {types:?}），循环回喂会丢参考帧"
            ));
        }
    }
    Ok(groups.len())
}

/// 校验一份 Opus 码流：单包 20ms。
///
/// 下界排除 OpusHead / 注释页残留（空包），上界 256 是「明显不是
/// libopus 20ms 单声道帧」的哨兵，超出说明容器没解干净。
pub fn validate_opus(packets: &[Vec<u8>]) -> Result<usize, String> {
    if packets.is_empty() {
        return Err("Opus 资产为空".into());
    }
    for (i, p) in packets.iter().enumerate() {
        if p.is_empty() {
            return Err(format!("Opus 第 {i} 包为空（可能是注释页残留）"));
        }
        // 太小也不是 libopus 20ms 单声道帧：TOC(1) + 配置/载荷至少还有几字节。
        // 这个下界把「跨页续传被切出来的碎片」挡在门外。
        if p.len() < 4 {
            return Err(format!(
                "Opus 第 {i} 包只有 {} 字节，不是 20ms libopus 帧（疑似容器碎片）",
                p.len()
            ));
        }
        if p.starts_with(b"OpusHead") || p.starts_with(b"OpusTags") {
            return Err(format!("Opus 第 {i} 包是容器头，未解干净"));
        }
        if p.len() > 256 {
            return Err(format!("Opus 第 {i} 包 {} 字节过大，容器未解干净", p.len()));
        }
    }
    Ok(packets.len())
}

/// 扫出 Annex B 里的 NALU 类型列表（取每个起始码后的第一个字节 & 0x1F）。
fn nalu_types(annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 {
            if annexb[i + 2] == 1 {
                out.push(annexb[i + 3] & 0x1F);
                i += 4;
                continue;
            }
            if i + 5 <= annexb.len() && annexb[i + 2] == 0 && annexb[i + 3] == 1 {
                out.push(annexb[i + 4] & 0x1F);
                i += 5;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// 全部资产的有效性检查，`--interop` 启动时跑一次——有问题立刻报错，
/// 而不是在浏览器那边表现为「收到 N 帧、解码 0 帧」。
pub fn validate_all() -> Result<(usize, usize, usize), String> {
    let v = validate_vp8(vp8_frames())?;
    let h = validate_h264(h264_frames())?;
    let o = validate_opus(opus_packets())?;
    Ok((v, h, o))
}

/// VP8 视频流配置（真实 libvpx 码流，640x360@15fps）。
pub fn vp8_video_stream() -> StreamConfig {
    StreamConfig {
        capability: MediaStream::Camera.codec_capability(),
        frame_bytes: vp8_frames()[0].clone(),
        duration: Duration::from_millis(1_000 / ASSET_FPS),
        video: true,
    }
}

/// H.264 视频流配置（真实 x264 码流，640x360@15fps，每组 SPS+PPS+IDR）。
pub fn h264_video_stream() -> StreamConfig {
    StreamConfig {
        capability: MediaStream::ScreenShare.codec_capability(),
        frame_bytes: h264_frames()[0].clone(),
        duration: Duration::from_millis(1_000 / ASSET_FPS),
        video: true,
    }
}

/// Opus 音频流配置（真实 libopus 码流，20ms / 48kHz）。
pub fn opus_audio_stream() -> StreamConfig {
    StreamConfig::audio(opus_packets()[0].clone())
}

/// VP8 资产第 `i` 帧（按长度取模循环）。
pub fn vp8_frame(i: usize) -> Vec<u8> {
    let f = vp8_frames();
    f[i % f.len()].clone()
}

/// H.264 资产第 `i` 组（按长度取模循环）。
pub fn h264_frame(i: usize) -> Vec<u8> {
    let f = h264_frames();
    f[i % f.len()].clone()
}

/// Opus 资产第 `i` 包（按长度取模循环）。
pub fn opus_packet(i: usize) -> Vec<u8> {
    let p = opus_packets();
    p[i % p.len()].clone()
}

/// 三份资产各自的载荷帧数（报告里用来证明喂的确实是循环资产）。
pub fn frame_counts() -> (usize, usize, usize) {
    (
        vp8_frames().len(),
        h264_frames().len(),
        opus_packets().len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 资产必须是可用的：VP8 全关键帧、H.264 每组含 IDR、Opus 无容器残留。
    #[test]
    fn assets_are_decodable_loops() {
        let (v, h, o) = validate_all().expect("码流资产校验失败");
        assert_eq!(v, 30, "VP8 资产应为 30 帧（与生成脚本 FRAMES 一致）");
        assert_eq!(h, 30, "H.264 资产应为 30 组（与生成脚本 FRAMES 一致）");
        assert!(o >= 29, "Opus 资产应有 ~30 个 20ms 包，实际 {o}");
    }

    /// 循环回喂不越界。
    #[test]
    fn loop_index_wraps() {
        assert_eq!(vp8_frame(0), vp8_frame(30));
        assert_eq!(h264_frame(0), h264_frame(30));
        assert_eq!(opus_packet(0), opus_packet(opus_packets().len()));
    }

    /// 校验函数能识别坏资产。
    #[test]
    fn validators_reject_bad_payloads() {
        assert!(validate_vp8(&[]).is_err(), "空 VP8 资产必须报错");
        assert!(
            validate_vp8(&[vec![0x00, 0x00, 0x00]]).is_err(),
            "非关键帧 VP8 必须报错"
        );
        // 合法关键帧：首字节 0x10（bit4 置位）
        assert!(validate_vp8(&[vec![0x10, 0x88, 0x01, 0x02]]).is_ok());
        assert!(validate_h264(&[]).is_err(), "空 H.264 资产必须报错");
        // 只有 SPS（type 7）+ PPS（type 8），没有 IDR → 必须报错
        assert!(validate_h264(&[vec![0, 0, 0, 1, 0x67, 0, 0, 1, 0x68]]).is_err());
        // 含 IDR（type 5）→ 通过
        assert!(validate_h264(&[vec![0, 0, 1, 0x65, 0xAA]]).is_ok());
        assert!(validate_opus(&[]).is_err(), "空 Opus 资产必须报错");
        assert!(validate_opus(&[vec![0u8]]).is_err(), "空包必须报错");
        assert!(validate_opus(&[vec![0xF8]]).is_err(), "过小碎片必须报错");
        assert!(validate_opus(&[b"OpusHead".to_vec()]).is_err(), "容器头必须报错");
        assert!(validate_opus(&[vec![0u8; 257]]).is_err(), "过大的包必须报错");
        assert!(validate_opus(&[vec![0xF8, 0xAA, 0x11, 0x03]]).is_ok(), "正常 Opus 帧应通过");
    }

    /// NALU 类型扫描同时认 3 字节和 4 字节起始码。
    #[test]
    fn nalu_scan_handles_both_startcode_lengths() {
        let b = [0u8, 0, 0, 1, 0x67, 0, 0, 1, 0x65, 0x90, 0, 0, 0, 1, 0x68];
        assert_eq!(nalu_types(&b), vec![7, 5, 8]);
    }
}
