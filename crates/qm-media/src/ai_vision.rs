//! Real-time Computer Vision (CV) + Multimodal VLM/LLM side-channel pipeline.
//!
//! Designed to run off the SFU RTP hot path:
//! - [`KeyframeSampler`] rate-limits frame extraction (e.g. 5 FPS for YOLO/ONNX CV,
//!   or 0.3 FPS for VLM screen-share Q&A).
//! - [`VisionFrameResult`] serializes bounding boxes & alerts for WebRTC DataChannel
//!   overlay rendering (`web/sdk/cv-overlay.js`) with zero video re-encoding.
//! - [`AiGatewayConfig`] builds local SiliconFlow / vLLM OpenAI-compatible VLM & LLM
//!   requests while strictly rejecting public internet endpoints.

/// One normalized CV detection bounding box in `[0.0, 1.0]` coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectionBox {
    pub label: String,
    pub confidence: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub alert: bool,
}

/// Detection result for one video frame, delivered over WebRTC DataChannel.
#[derive(Debug, Clone)]
pub struct VisionFrameResult {
    pub room_id: String,
    pub stream_id: String,
    pub frame_ts_ms: u64,
    pub boxes: Vec<DetectionBox>,
}

impl VisionFrameResult {
    /// Serialize to compact JSON for WebRTC DataChannel overlay rendering.
    pub fn to_datachannel_json(&self) -> String {
        let boxes_json: Vec<String> = self
            .boxes
            .iter()
            .map(|b| {
                format!(
                    "{{\"label\":\"{}\",\"conf\":{:.2},\"x\":{:.4},\"y\":{:.4},\"w\":{:.4},\"h\":{:.4},\"alert\":{}}}",
                    b.label.replace('"', "\\\""),
                    b.confidence,
                    b.x,
                    b.y,
                    b.w,
                    b.h,
                    b.alert
                )
            })
            .collect();
        format!(
            "{{\"type\":\"cv_boxes\",\"room\":\"{}\",\"stream\":\"{}\",\"ts\":{},\"boxes\":[{}]}}",
            self.room_id,
            self.stream_id,
            self.frame_ts_ms,
            boxes_json.join(",")
        )
    }
}

/// Side-channel frame sampler that decouples CV/VLM inference rate from 30fps RTP forwarding.
#[derive(Debug, Clone)]
pub struct KeyframeSampler {
    interval_ms: u64,
    last_sampled_ms: Option<u64>,
}

impl KeyframeSampler {
    pub const fn new(interval_ms: u64) -> Self {
        Self {
            interval_ms,
            last_sampled_ms: None,
        }
    }

    /// Returns `true` if the frame at `now_ms` should be dispatched to the AI/CV gateway.
    pub fn should_sample(&mut self, now_ms: u64) -> bool {
        match self.last_sampled_ms {
            None => {
                self.last_sampled_ms = Some(now_ms);
                true
            }
            Some(prev) if now_ms.saturating_sub(prev) >= self.interval_ms => {
                self.last_sampled_ms = Some(now_ms);
                true
            }
            _ => false,
        }
    }
}

/// Local SiliconFlow / vLLM multimodal AI gateway configuration.
#[derive(Debug, Clone)]
pub struct AiGatewayConfig {
    pub base_url: String,
    pub vlm_model: String,
    pub llm_model: String,
}

impl Default for AiGatewayConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:3000/v1".into(),
            vlm_model: "Qwen/Qwen2.5-VL-7B-Instruct".into(),
            llm_model: "Qwen/Qwen2.5-7B-Instruct".into(),
        }
    }
}

impl AiGatewayConfig {
    fn ensure_private_url(&self) -> Result<(), &'static str> {
        let u = self.base_url.as_str();
        let ok = u.starts_with("http://127.0.0.1")
            || u.starts_with("http://localhost")
            || u.starts_with("http://192.168.")
            || u.starts_with("http://10.");
        if ok {
            Ok(())
        } else {
            Err("ai_gateway.base_url must be a local or private LAN address")
        }
    }

    /// Build an OpenAI-compatible multimodal VLM request for screen-share / camera Q&A.
    pub fn build_vlm_qa_payload(
        &self,
        jpeg_base64: &str,
        question: &str,
    ) -> Result<String, &'static str> {
        self.ensure_private_url()?;
        let q = question.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!(
            "{{\"model\":\"{}\",\"messages\":[{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}},{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"data:image/jpeg;base64,{}\"}}}}]}}]}}",
            self.vlm_model, q, jpeg_base64
        ))
    }

    /// Build an LLM request for the AI Virtual Participant / Meeting Copilot.
    pub fn build_copilot_payload(
        &self,
        system_prompt: &str,
        transcript: &str,
    ) -> Result<String, &'static str> {
        self.ensure_private_url()?;
        let sys = system_prompt.replace('\\', "\\\\").replace('"', "\\\"");
        let txt = transcript.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!(
            "{{\"model\":\"{}\",\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":\"{}\"}}]}}",
            self.llm_model, sys, txt
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_and_cv_datachannel_json() {
        let mut sampler = KeyframeSampler::new(200); // 5 FPS
        assert!(sampler.should_sample(1000));
        assert!(!sampler.should_sample(1100));
        assert!(sampler.should_sample(1200));

        let res = VisionFrameResult {
            room_id: "factory-1".into(),
            stream_id: "cam-01".into(),
            frame_ts_ms: 1200,
            boxes: vec![DetectionBox {
                label: "no_helmet".into(),
                confidence: 0.94,
                x: 0.2,
                y: 0.1,
                w: 0.15,
                h: 0.25,
                alert: true,
            }],
        };
        let json = res.to_datachannel_json();
        assert!(json.contains("\"type\":\"cv_boxes\""));
        assert!(json.contains("\"label\":\"no_helmet\""));
        assert!(json.contains("\"alert\":true"));
    }

    #[test]
    fn vlm_and_copilot_enforce_private_lan() {
        let cfg = AiGatewayConfig::default();
        let vlm = cfg.build_vlm_qa_payload("AAAA", "图中有几个人？").unwrap();
        assert!(vlm.contains("Qwen2.5-VL-7B-Instruct"));
        let copilot = cfg.build_copilot_payload("你是会议助手", "总结刚才的讨论").unwrap();
        assert!(copilot.contains("Qwen2.5-7B-Instruct"));

        let public = AiGatewayConfig {
            base_url: "https://api.openai.com/v1".into(),
            ..cfg
        };
        assert!(public.build_vlm_qa_payload("AAAA", "hi").is_err());
    }
}
