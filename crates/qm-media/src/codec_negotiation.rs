//! codec 协商与回退策略（验收标准 4）。
//!
//! 需求：对端不支持 H.264 时降级 VP8，音频始终保 Opus。
//!
//! 设计要点：
//! * **纯函数 + 可单测** —— [`negotiate`] / [`negotiate_video`] / [`fallback_video`]
//!   不碰任何网络与异步原语，`cargo test` 可离线逐条断言。
//! * **降级只发生在视频侧** —— 音频没有"回退"这条路径，浏览器只解码 Opus；
//!   对端连 Opus 都不支持时按硬失败处理（[`NegotiationError::NoCommonAudioCodec`]），
//!   因为没有可接受的降级目标，静默切换只会造成"会议里听不到声音"的隐性故障。
//! * **回退原因留痕** —— [`NegotiationResult::degraded_from`] 记录原始请求，
//!   验收报告与前端提示都从这里取。
//! * **SFU 不重新编码** —— 本策略只对"本端作为发送方要发什么"做决策，
//!   SFU 侧的转发由 `qm-sfu` 按 RTP 载荷透传，两者不冲突。

use qm_common::error::Error;

use crate::codec_id::{CodecId, OPUS_SAMPLE_RATE as OPUS_CLOCK_RATE};

/// 一个可协商的 codec 声明（对端能力或本端意愿）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodecOffer {
    /// 编解码标识。
    pub codec: CodecId,
    /// 时钟频率（视频 90000 / 音频 48000）。
    pub clock_rate: u32,
    /// 声道数（音频有意义，视频为 0）。
    pub channels: u16,
}

impl CodecOffer {
    /// 是否视频 codec。
    pub fn is_video(self) -> bool {
        self.codec.is_video()
    }

    /// 是否音频 codec。
    pub fn is_audio(self) -> bool {
        matches!(self.codec, CodecId::Opus)
    }

    /// 规范比较用的键（不区分时钟/声道差异，只要 codec 与速率/声道对得上）。
    pub fn key(self) -> (CodecId, u32, u16) {
        (self.codec, self.clock_rate, self.channels)
    }
}

impl std::fmt::Display for CodecOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_audio() {
            write!(f, "{}/{}x{}", self.codec, self.clock_rate, self.channels)
        } else {
            write!(f, "{}/{}", self.codec, self.clock_rate)
        }
    }
}

/// 视频降级顺序：优先 H.264（编码效率高、屏幕共享压缩好），不支持就 VP8。
pub const VIDEO_FALLBACK_CHAIN: [CodecId; 2] = [CodecId::H264, CodecId::Vp8];
/// 音频唯一目标：Opus。
pub const AUDIO_REQUIRED: CodecId = CodecId::Opus;

/// 一次协商的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiationResult {
    /// 最终选定的视频 codec（`negotiate` 一定有值；纯音频会议走 [`negotiate_audio_only`] 时才为空）。
    pub video: Option<CodecId>,
    /// 音频永远是 Opus（否则协商失败，不产生结果）。
    pub audio: CodecId,
    /// 若视频发生了降级，这里是原始请求的 codec。
    pub degraded_from: Option<CodecId>,
}

impl NegotiationResult {
    /// 是否发生了视频降级。
    pub fn degraded(&self) -> bool {
        self.degraded_from.is_some()
    }

    /// 降级描述（给前端/报告用）。
    pub fn degradation_message(&self) -> Option<String> {
        self.degraded_from.map(|from| {
            format!(
                "对端不支持 {}，视频已降级为 {}",
                from.label(),
                self.video.map(|v| v.label()).unwrap_or_default()
            )
        })
    }
}

/// 协商失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegotiationError {
    /// 对端音频能力里没有任何 Opus —— 音频无降级路径，必须失败。
    NoCommonAudioCodec,
    /// 对端视频能力里既没有 H.264 也没有 VP8。
    NoCommonVideoCodec,
    /// 输入里混入了未知 codec。
    Unsupported { codec: CodecId },
}

impl std::fmt::Display for NegotiationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCommonAudioCodec => write!(f, "对端不支持 Opus，音频无法建立"),
            Self::NoCommonVideoCodec => write!(f, "对端不支持 H.264/VP8，视频无法建立"),
            Self::Unsupported { codec } => write!(f, "未知的 codec：{codec}"),
        }
    }
}

impl std::error::Error for NegotiationError {}

impl From<NegotiationError> for Error {
    fn from(e: NegotiationError) -> Self {
        Error::Codec {
            codec: "negotiation".to_string(),
            message: e.to_string(),
        }
    }
}

/// 视频降级决策：按 [`VIDEO_FALLBACK_CHAIN`] 顺序找对端支持的第一项。
///
/// 返回 `Some((selected, degraded_from))`，`degraded_from` 仅在 `selected != request`
/// 时非空；对端不支持任何视频 codec 时返回 `Err`。
pub fn fallback_video(
    request: CodecId,
    remote_video: &[CodecOffer],
) -> std::result::Result<(CodecId, Option<CodecId>), NegotiationError> {
    // 从请求在降级链中的位置起向后找第一项对端支持的 codec ——
    // 绝不向上"升级"（请求 VP8 时即使对端有 H.264 也发 VP8）。
    let start = VIDEO_FALLBACK_CHAIN
        .iter()
        .position(|c| *c == request)
        .ok_or(NegotiationError::Unsupported { codec: request })?;
    for cand in VIDEO_FALLBACK_CHAIN.iter().skip(start) {
        if is_offered(remote_video, *cand) {
            let degraded = (*cand != request).then_some(request);
            return Ok((*cand, degraded));
        }
    }
    Err(NegotiationError::NoCommonVideoCodec)
}

/// 完整协商：视频按需求做降级，音频硬保 Opus（48 kHz）。
///
/// * `remote_capabilities` —— 对端 SDP 里声明的全部 codec。
/// * `want_h264` —— 本端想要 H.264（如屏幕共享）；`false` 则按 VP8 目标协商。
///
/// 本函数只服务"要开视频"的会议；只开麦不开视频的场合用 [`negotiate_audio_only`]，
/// 否则"对端没有视频 codec"会被误判为整场协商失败（验收标准 4 要求降级路径可复现，
/// 而不是靠静默丢弃视频来规避）。
pub fn negotiate(
    remote_capabilities: &[CodecOffer],
    want_h264: bool,
) -> std::result::Result<NegotiationResult, NegotiationError> {
    let video_caps = remote_capabilities
        .iter()
        .copied()
        .filter(|c| c.is_video())
        .collect::<Vec<_>>();
    let audio_caps = remote_capabilities
        .iter()
        .copied()
        .filter(|c| c.is_audio())
        .collect::<Vec<_>>();

    // 音频：只接受 48 kHz Opus（浏览器侧唯一可解码的音频 codec），没有降级路径。
    require_opus(&audio_caps)?;

    let request = if want_h264 {
        CodecId::H264
    } else {
        CodecId::Vp8
    };
    let (video, degraded_from) = fallback_video(request, &video_caps)?;

    Ok(NegotiationResult {
        video: Some(video),
        audio: AUDIO_REQUIRED,
        degraded_from,
    })
}

/// 纯音频会议协商：只校验 Opus（48 kHz），不要求任何视频 codec。
pub fn negotiate_audio_only(
    remote_capabilities: &[CodecOffer],
) -> std::result::Result<NegotiationResult, NegotiationError> {
    let audio_caps = remote_capabilities
        .iter()
        .copied()
        .filter(|c| c.is_audio())
        .collect::<Vec<_>>();
    require_opus(&audio_caps)?;
    Ok(NegotiationResult {
        video: None,
        audio: AUDIO_REQUIRED,
        degraded_from: None,
    })
}

/// 断言对端提供了 48 kHz Opus，否则 [`NegotiationError::NoCommonAudioCodec`]。
fn require_opus(audio_caps: &[CodecOffer]) -> std::result::Result<(), NegotiationError> {
    if !audio_caps
        .iter()
        .any(|c| c.codec == AUDIO_REQUIRED && c.clock_rate == OPUS_CLOCK_RATE)
    {
        return Err(NegotiationError::NoCommonAudioCodec);
    }
    Ok(())
}

/// 只协商视频侧（音频另算的场合，例如纯视频转发通道）。
pub fn negotiate_video(
    remote_video: &[CodecOffer],
    want_h264: bool,
) -> std::result::Result<Option<CodecId>, NegotiationError> {
    if remote_video.is_empty() {
        return Ok(None);
    }
    let request = if want_h264 {
        CodecId::H264
    } else {
        CodecId::Vp8
    };
    fallback_video(request, remote_video).map(|(v, _)| Some(v))
}

/// 是否被 offer 覆盖（忽略声道/时钟细节，只认 codec 标识）。
fn is_offered(remote: &[CodecOffer], codec: CodecId) -> bool {
    remote.iter().any(|c| c.codec == codec)
}

/// 生成一份协商结果的可序列化摘要（报告用）。
pub fn summary(res: &NegotiationResult) -> serde_json::Value {
    serde_json::json!({
        "video": res.video.map(|v| v.label()),
        "audio": res.audio.label(),
        "video_rtpmap": res.video.map(|v| v.rtpmap()),
        "audio_rtpmap": res.audio.rtpmap(),
        "degraded": res.degraded(),
        "degradation_message": res.degradation_message(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟一份典型 Chrome 的 `getCapabilities`（含 H.264/VP8/VP9/AV1/Opus）。
    fn chrome_caps() -> Vec<CodecOffer> {
        vec![
            CodecOffer { codec: CodecId::H264, clock_rate: 90_000, channels: 0 },
            CodecOffer { codec: CodecId::Vp8, clock_rate: 90_000, channels: 0 },
            CodecOffer { codec: CodecId::Opus, clock_rate: 48_000, channels: 2 },
        ]
    }

    /// 模拟一份只支持 VP8 的对端（旧浏览器 / 精简 SFU）。
    fn vp8_only_caps() -> Vec<CodecOffer> {
        vec![
            CodecOffer { codec: CodecId::Vp8, clock_rate: 90_000, channels: 0 },
            CodecOffer { codec: CodecId::Opus, clock_rate: 48_000, channels: 2 },
        ]
    }

    /// 验收标准 4：对端不支持 H.264 时降级 VP8，音频保 Opus。
    #[test]
    fn video_falls_back_from_h264_to_vp8_when_unsupported() {
        let res = negotiate(&vp8_only_caps(), true).unwrap();
        assert_eq!(res.video, Some(CodecId::Vp8));
        assert_eq!(res.audio, CodecId::Opus);
        assert!(res.degraded());
        assert_eq!(res.degraded_from, Some(CodecId::H264));
        assert!(res.degradation_message().unwrap().contains("H.264"));
    }

    /// 对端支持 H.264 时不降级。
    #[test]
    fn no_degradation_when_h264_supported() {
        let res = negotiate(&chrome_caps(), true).unwrap();
        assert_eq!(res.video, Some(CodecId::H264));
        assert_eq!(res.audio, CodecId::Opus);
        assert!(!res.degraded());
        assert_eq!(res.degraded_from, None);
    }

    /// 本端只要 VP8 时对端有 H.264 也不升级。
    #[test]
    fn does_not_upgrade_when_vp8_requested() {
        let res = negotiate(&chrome_caps(), false).unwrap();
        assert_eq!(res.video, Some(CodecId::Vp8));
        assert!(!res.degraded());
    }

    /// 音频永远保 Opus（降级只发生在视频侧）。
    #[test]
    fn audio_always_opus_regardless_of_video() {
        for want_h264 in [true, false] {
            for caps in [chrome_caps(), vp8_only_caps()] {
                let res = negotiate(&caps, want_h264).unwrap();
                assert_eq!(res.audio, CodecId::Opus, "音频必须保 Opus");
            }
        }
    }

    /// 对端连 Opus 都不支持 → 硬失败，不做静默降级。
    #[test]
    fn missing_opus_is_a_hard_failure() {
        let caps = vec![CodecOffer {
            codec: CodecId::H264,
            clock_rate: 90_000,
            channels: 0,
        }];
        let err = negotiate(&caps, true).unwrap_err();
        assert_eq!(err, NegotiationError::NoCommonAudioCodec);
    }

    /// 要求视频的会议而对端没有视频 codec → 失败（音频-only 不合法，视频不可静默丢弃）。
    #[test]
    fn missing_all_video_codecs_fails() {
        let caps = vec![CodecOffer {
            codec: CodecId::Opus,
            clock_rate: 48_000,
            channels: 2,
        }];
        for want_h264 in [true, false] {
            match negotiate(&caps, want_h264) {
                Err(NegotiationError::NoCommonVideoCodec) => {}
                other => panic!("应为 NoCommonVideoCodec，实际 {other:?}"),
            }
        }
        assert!(fallback_video(CodecId::H264, &[]).is_err());
    }

    /// 纯音频会议（对端没有视频能力）是合法场景。
    #[test]
    fn audio_only_meeting_is_valid() {
        let caps = vec![CodecOffer {
            codec: CodecId::Opus,
            clock_rate: 48_000,
            channels: 2,
        }];
        let res = negotiate_audio_only(&caps).unwrap();
        assert_eq!(res.video, None);
        assert_eq!(res.audio, CodecId::Opus);
        assert!(!res.degraded());
    }

    /// `fallback_video` 单独行为：降级链顺序是 H.264 → VP8。
    #[test]
    fn fallback_chain_order_is_h264_then_vp8() {
        let only_vp8 = vec![CodecOffer {
            codec: CodecId::Vp8,
            clock_rate: 90_000,
            channels: 0,
        }];
        let only_h264 = vec![CodecOffer {
            codec: CodecId::H264,
            clock_rate: 90_000,
            channels: 0,
        }];

        assert_eq!(
            fallback_video(CodecId::H264, &only_vp8).unwrap(),
            (CodecId::Vp8, Some(CodecId::H264))
        );
        assert_eq!(
            fallback_video(CodecId::H264, &only_h264).unwrap(),
            (CodecId::H264, None)
        );
        assert!(fallback_video(CodecId::H264, &[]).is_err());
        assert_eq!(
            fallback_video(CodecId::Vp8, &only_vp8).unwrap(),
            (CodecId::Vp8, None)
        );
        assert_eq!(VIDEO_FALLBACK_CHAIN, [CodecId::H264, CodecId::Vp8]);
    }

    /// Opus 只认 48 kHz：44.1 kHz 的声明是畸形 SDP，按"音频无法建立"硬失败。
    #[test]
    fn opus_rejects_a_wrong_clock_rate() {
        let wrong_clock = vec![
            CodecOffer { codec: CodecId::Opus, clock_rate: 44_100, channels: 1 },
        ];
        assert_eq!(
            negotiate(&wrong_clock, false).unwrap_err(),
            NegotiationError::NoCommonAudioCodec
        );
        assert_eq!(negotiate_audio_only(&wrong_clock).unwrap_err(), NegotiationError::NoCommonAudioCodec);
    }

    /// 报告摘要可序列化（codec 用规范名，降级留痕）。
    #[test]
    fn summary_is_serializable() {
        let res = negotiate(&vp8_only_caps(), true).unwrap();
        let v = summary(&res);
        assert_eq!(v["video"], "VP8");
        assert_eq!(v["audio"], "Opus");
        assert_eq!(v["degraded"], true);
        assert!(v["degradation_message"].as_str().unwrap().contains("H.264"));
        let _s: String = serde_json::to_string(&v).unwrap();
    }

    /// 未识别 codec 显式报错，不静默忽略。
    #[test]
    fn unknown_codec_is_reported() {
        let err = fallback_video(CodecId::Opus, &chrome_caps()).unwrap_err();
        assert!(matches!(err, NegotiationError::Unsupported { .. }));
    }
}
