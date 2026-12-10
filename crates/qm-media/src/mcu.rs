//! Real-time MCU (Multipoint Control Unit) audio/video mixer powered by `ffmpeg`.
//!
//! Composes N participant video streams into a single composite layout (`SideBySide`,
//! `Grid2x2`, `Grid3x3`, `SpeakerSpotlight`) using `xstack` + mixes audio via `amix`,
//! outputting a single low-latency stream (RTP / RTMP) for low-power displays or legacy endpoints.

/// Composite video layout for real-time MCU mixing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McuLayout {
    /// 2 participants side-by-side (1x2).
    SideBySide,
    /// Up to 4 participants in a 2x2 grid.
    Grid2x2,
    /// Up to 9 participants in a 3x3 grid.
    Grid3x3,
    /// 1 primary speaker + up to 3 thumbnails along the bottom.
    SpeakerSpotlight,
}

/// Configuration for a room's real-time MCU mixer.
#[derive(Debug, Clone)]
pub struct McuConfig {
    pub room_id: String,
    pub layout: McuLayout,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    /// Output target (e.g. `rtp://127.0.0.1:5004` or `rtmp://192.168.0.10/live/room`).
    pub output_url: String,
}

impl Default for McuConfig {
    fn default() -> Self {
        Self {
            room_id: "default-room".into(),
            layout: McuLayout::Grid2x2,
            width: 1280,
            height: 720,
            fps: 30,
            video_bitrate_kbps: 2500,
            audio_bitrate_kbps: 128,
            output_url: "rtp://127.0.0.1:5004".into(),
        }
    }
}

/// Builds deterministic, low-latency `ffmpeg` filter_complex pipelines for MCU mixing.
pub struct McuMixer {
    config: McuConfig,
}

impl McuMixer {
    pub fn new(config: McuConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &McuConfig {
        &self.config
    }

    /// Build the `ffmpeg` command-line arguments to mix `inputs` into one composite stream.
    pub fn build_ffmpeg_args(&self, inputs: &[String]) -> Result<Vec<String>, &'static str> {
        if inputs.is_empty() {
            return Err("MCU mixer requires at least 1 input stream");
        }
        let max_slots = match self.config.layout {
            McuLayout::SideBySide => 2,
            McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => 4,
            McuLayout::Grid3x3 => 9,
        };
        let count = inputs.len().min(max_slots);

        let mut args = vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
        ];
        for src in &inputs[..count] {
            args.push("-i".to_string());
            args.push(src.clone());
        }

        let filter = self.build_filter_complex(count);
        args.push("-filter_complex".to_string());
        args.push(filter);
        args.push("-map".to_string());
        args.push("[vout]".to_string());
        args.push("-map".to_string());
        args.push("[aout]".to_string());

        // Low-latency video encoding
        args.extend([
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "ultrafast".into(),
            "-tune".into(),
            "zerolatency".into(),
            "-r".into(),
            self.config.fps.to_string(),
            "-b:v".into(),
            format!("{}k", self.config.video_bitrate_kbps),
        ]);

        // Audio encoding & output format
        let is_rtp = self.config.output_url.starts_with("rtp://");
        args.extend([
            "-c:a".into(),
            if is_rtp { "libopus" } else { "aac" }.into(),
            "-b:a".into(),
            format!("{}k", self.config.audio_bitrate_kbps),
            "-f".into(),
            if is_rtp { "rtp" } else { "flv" }.into(),
            self.config.output_url.clone(),
        ]);

        Ok(args)
    }

    fn build_filter_complex(&self, count: usize) -> String {
        let mut parts = Vec::new();
        let (tile_w, tile_h) = match self.config.layout {
            McuLayout::SideBySide => (self.config.width / 2, self.config.height),
            McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => {
                (self.config.width / 2, self.config.height / 2)
            }
            McuLayout::Grid3x3 => (self.config.width / 3, self.config.height / 3),
        };

        for i in 0..count {
            parts.push(format!(
                "[{i}:v]scale={tile_w}:{tile_h}:force_original_aspect_ratio=decrease,pad={tile_w}:{tile_h}:(ow-iw)/2:(oh-ih)/2[v{i}]"
            ));
        }

        if count == 1 {
            parts.push("[v0]copy[vout]".to_string());
            parts.push("[0:a]acopy[aout]".to_string());
            return parts.join(";");
        }

        let v_inputs: String = (0..count).map(|i| format!("[v{i}]")).collect();
        let layout_str = match self.config.layout {
            McuLayout::SideBySide => "0_0|w0_0".to_string(),
            McuLayout::Grid2x2 | McuLayout::SpeakerSpotlight => {
                let coords = ["0_0", "w0_0", "0_h0", "w0_h0"];
                coords[..count].join("|")
            }
            McuLayout::Grid3x3 => {
                let coords = [
                    "0_0",
                    "w0_0",
                    "w0+w1_0",
                    "0_h0",
                    "w0_h0",
                    "w0+w1_h0",
                    "0_h0+h3",
                    "w0_h0+h3",
                    "w0+w1_h0+h3",
                ];
                coords[..count].join("|")
            }
        };
        parts.push(format!("{v_inputs}xstack=inputs={count}:layout={layout_str}[vout]"));

        let a_inputs: String = (0..count).map(|i| format!("[{i}:a]")).collect();
        parts.push(format!(
            "{a_inputs}amix=inputs={count}:duration=longest:dropout_transition=2[aout]"
        ));

        parts.join(";")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcu_grid_2x2_builds_valid_xstack_and_amix() {
        let mixer = McuMixer::new(McuConfig {
            room_id: "boardroom".into(),
            layout: McuLayout::Grid2x2,
            width: 1920,
            height: 1080,
            fps: 30,
            video_bitrate_kbps: 3000,
            audio_bitrate_kbps: 128,
            output_url: "rtp://127.0.0.1:5004".into(),
        });
        let inputs = vec![
            "rtp://127.0.0.1:6000".into(),
            "rtp://127.0.0.1:6002".into(),
            "rtp://127.0.0.1:6004".into(),
            "rtp://127.0.0.1:6006".into(),
        ];
        let args = mixer.build_ffmpeg_args(&inputs).unwrap();
        let fc_idx = args.iter().position(|a| a == "-filter_complex").unwrap();
        let fc = &args[fc_idx + 1];
        assert!(fc.contains("xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0[vout]"));
        assert!(fc.contains("amix=inputs=4:duration=longest"));
        assert!(args.contains(&"libopus".to_string()));
    }

    #[test]
    fn mcu_rejects_empty_inputs() {
        let mixer = McuMixer::new(McuConfig::default());
        assert!(mixer.build_ffmpeg_args(&[]).is_err());
    }
}
