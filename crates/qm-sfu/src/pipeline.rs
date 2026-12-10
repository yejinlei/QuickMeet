//! Unified room media pipeline wiring GCC/TWCC BWE + Simulcast/Dynacast + E2EE.

use std::collections::HashMap;

use crate::bwe::BandwidthEstimator;
use crate::e2ee::{inspect_e2ee_frame, E2eeKeyEpoch};
use crate::simulcast::{SimulcastLayer, SimulcastRouter};

/// Combines BWE, Simulcast/Dynacast, and E2EE metadata for a single room publisher.
pub struct RoomMediaPipeline {
    pub room_id: String,
    pub simulcast: SimulcastRouter,
    pub bwe_by_sub: HashMap<String, BandwidthEstimator>,
    pub e2ee_epoch: Option<E2eeKeyEpoch>,
}

impl RoomMediaPipeline {
    pub fn new(room_id: impl Into<String>, enable_e2ee: bool) -> Self {
        Self {
            room_id: room_id.into(),
            simulcast: SimulcastRouter::new(),
            bwe_by_sub: HashMap::new(),
            e2ee_epoch: if enable_e2ee {
                Some(E2eeKeyEpoch::new(1))
            } else {
                None
            },
        }
    }

    /// Feed RTCP/TWCC feedback for a subscriber; automatically updates their Simulcast layer.
    pub fn on_rtcp_feedback(
        &mut self,
        subscriber_id: &str,
        loss_pct: f32,
        delay_gradient_ms: f32,
    ) -> SimulcastLayer {
        let bwe = self
            .bwe_by_sub
            .entry(subscriber_id.to_owned())
            .or_insert_with(|| BandwidthEstimator::new(2000, 200, 4000));
        bwe.on_feedback(loss_pct, delay_gradient_ms);
        let layer = bwe.recommended_layer();
        self.simulcast.subscribe(subscriber_id, layer);
        layer
    }

    /// Decide whether a media packet of `layer` should be forwarded to `subscriber_id`.
    /// When E2EE is enabled, validates the opaque E2EE trailer without decrypting.
    pub fn should_forward_packet(
        &self,
        subscriber_id: &str,
        layer: SimulcastLayer,
        payload: &[u8],
    ) -> bool {
        if !self.simulcast.should_forward(subscriber_id, layer) {
            return false;
        }
        if let Some(epoch) = self.e2ee_epoch {
            match inspect_e2ee_frame(payload) {
                Some((key_id, _)) => key_id == epoch.key_id,
                None => false,
            }
        } else {
            true
        }
    }

    /// Ratchet the room E2EE key epoch (e.g. when a member leaves).
    pub fn ratchet_e2ee_key(&mut self) -> Option<u8> {
        self.e2ee_epoch.as_mut().map(|e| {
            e.ratchet();
            e.key_id
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e2ee::E2EE_TRAILER_MAGIC;

    #[test]
    fn pipeline_wires_gcc_simulcast_and_e2ee() {
        let mut pipe = RoomMediaPipeline::new("room-v2", true);
        // Clean network -> High (1080p)
        let l1 = pipe.on_rtcp_feedback("sub-1", 0.0, 1.0);
        assert_eq!(l1, SimulcastLayer::High);

        // Valid E2EE frame with key_id=1
        let mut frame = vec![0x55; 24];
        frame.extend_from_slice(&[12, 1, E2EE_TRAILER_MAGIC]);
        assert!(pipe.should_forward_packet("sub-1", SimulcastLayer::High, &frame));
        assert!(!pipe.should_forward_packet("sub-1", SimulcastLayer::Low, &frame));

        // Ratchet key to 2 -> old key_id=1 frame rejected
        assert_eq!(pipe.ratchet_e2ee_key(), Some(2));
        assert!(!pipe.should_forward_packet("sub-1", SimulcastLayer::High, &frame));
    }
}
