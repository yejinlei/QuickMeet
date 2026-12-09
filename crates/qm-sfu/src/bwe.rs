//! Transport-Wide Congestion Control (TWCC / GCC) bandwidth estimator.
//!
//! Feeds [`crate::simulcast::SimulcastLayer::for_bandwidth`] so weak networks
//! automatically downgrade 1080p -> 720p -> 360p and recover smoothly.

use crate::simulcast::SimulcastLayer;

/// AIMD + delay-gradient GCC bandwidth estimator (kbps).
#[derive(Debug, Clone)]
pub struct BandwidthEstimator {
    estimated_kbps: u32,
    min_kbps: u32,
    max_kbps: u32,
}

impl BandwidthEstimator {
    pub fn new(initial_kbps: u32, min_kbps: u32, max_kbps: u32) -> Self {
        Self {
            estimated_kbps: initial_kbps.clamp(min_kbps, max_kbps),
            min_kbps,
            max_kbps,
        }
    }

    /// Update estimate from a TWCC/RTCP feedback interval:
    /// - `loss_pct`: packet loss percentage in `[0.0, 100.0]`
    /// - `delay_gradient_ms`: inter-arrival delay gradient (> 15 ms signals queue buildup)
    pub fn on_feedback(&mut self, loss_pct: f32, delay_gradient_ms: f32) -> u32 {
        if loss_pct > 10.0 || delay_gradient_ms > 25.0 {
            // Multiplicative decrease (GCC overuse / heavy loss)
            self.estimated_kbps = ((self.estimated_kbps as f32) * 0.70) as u32;
        } else if loss_pct > 2.0 || delay_gradient_ms > 10.0 {
            // Mild backoff
            self.estimated_kbps = ((self.estimated_kbps as f32) * 0.88) as u32;
        } else {
            // Additive / gentle multiplicative recovery
            self.estimated_kbps = ((self.estimated_kbps as f32) * 1.08 + 50.0) as u32;
        }
        self.estimated_kbps = self.estimated_kbps.clamp(self.min_kbps, self.max_kbps);
        self.estimated_kbps
    }

    pub const fn estimated_kbps(&self) -> u32 {
        self.estimated_kbps
    }

    /// Recommended Simulcast layer for the current bandwidth estimate.
    pub const fn recommended_layer(&self) -> SimulcastLayer {
        SimulcastLayer::for_bandwidth(self.estimated_kbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gcc_downgrades_on_congestion_and_recovers() {
        let mut bwe = BandwidthEstimator::new(2400, 200, 4000);
        assert_eq!(bwe.recommended_layer(), SimulcastLayer::High);

        // Heavy congestion -> drops from High to Mid/Low
        bwe.on_feedback(12.0, 30.0);
        bwe.on_feedback(12.0, 30.0);
        assert_eq!(bwe.recommended_layer(), SimulcastLayer::Mid);
        bwe.on_feedback(15.0, 40.0);
        assert_eq!(bwe.recommended_layer(), SimulcastLayer::Low);

        // Clean network -> smoothly recovers back to High
        for _ in 0..20 {
            bwe.on_feedback(0.0, 0.5);
        }
        assert_eq!(bwe.recommended_layer(), SimulcastLayer::High);
    }
}
