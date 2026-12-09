//! Server-side Egress Recorder (`ffmpeg` MP4/WebM) & Local SiliconFlow AI Summary Hook.

use std::path::PathBuf;

/// Egress recording output container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingFormat {
    Mp4,
    WebM,
}

/// Configuration for one room's server-side recording & local AI summary job.
#[derive(Debug, Clone)]
pub struct EgressJob {
    pub room_id: String,
    pub output_path: PathBuf,
    pub format: RecordingFormat,
    /// Local SiliconFlow OpenAI-compatible base URL (must be loopback or private LAN).
    pub ai_base_url: String,
    pub ai_model: String,
}

impl EgressJob {
    /// Build deterministic `ffmpeg` arguments to mux incoming SDP/RTP into a local file.
    pub fn ffmpeg_args(&self, input_sdp: &str) -> Vec<String> {
        let codec = match self.format {
            RecordingFormat::Mp4 => "libx264",
            RecordingFormat::WebM => "libvpx",
        };
        vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-protocol_whitelist".into(),
            "file,udp,rtp".into(),
            "-i".into(),
            input_sdp.to_owned(),
            "-c:v".into(),
            codec.into(),
            "-c:a".into(),
            "aac".into(),
            "-y".into(),
            self.output_path.to_string_lossy().into_owned(),
        ]
    }

    /// Build a SiliconFlow-compatible `/v1/chat/completions` JSON payload for meeting minutes.
    /// Rejects non-local/public URLs to enforce private-deployment compliance.
    pub fn build_ai_summary_request(&self, transcript: &str) -> Result<String, &'static str> {
        let url = self.ai_base_url.as_str();
        let is_private = url.starts_with("http://127.0.0.1")
            || url.starts_with("http://localhost")
            || url.starts_with("http://192.168.")
            || url.starts_with("http://10.");
        if !is_private {
            return Err("ai_base_url must point to a local or private LAN SiliconFlow endpoint");
        }
        let escaped = transcript.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!(
            "{{\"model\":\"{}\",\"messages\":[{{\"role\":\"system\",\"content\":\"请根据以下会议转写生成结构化中文会议纪要与待办事项。\"}},{{\"role\":\"user\",\"content\":\"{}\"}}]}}",
            self.ai_model, escaped
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egress_ffmpeg_args_and_private_ai_guard() {
        let job = EgressJob {
            room_id: "room-42".into(),
            output_path: PathBuf::from("./data/meetings/room-42.mp4"),
            format: RecordingFormat::Mp4,
            ai_base_url: "http://127.0.0.1:3000/v1".into(),
            ai_model: "Qwen/Qwen2.5-7B-Instruct".into(),
        };
        let args = job.ffmpeg_args("in.sdp");
        assert!(args.contains(&"libx264".to_string()));
        let payload = job.build_ai_summary_request("今天讨论了QuickRelay上线计划").unwrap();
        assert!(payload.contains("Qwen/Qwen2.5-7B-Instruct"));

        // Public URL must be rejected
        let bad = EgressJob {
            ai_base_url: "https://api.openai.com/v1".into(),
            ..job
        };
        assert!(bad.build_ai_summary_request("hello").is_err());
    }
}
