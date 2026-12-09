//! Simulcast (3-layer 360p/720p/1080p) + Dynacast (on-demand pause when 0 subscribers).

use std::collections::{HashMap, HashSet};

/// Video quality layer (RFC 8853 RID conventions: `"q"`, `"h"`, `"f"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SimulcastLayer {
    /// 360p (~300 kbps)
    Low = 0,
    /// 720p (~900 kbps)
    Mid = 1,
    /// 1080p (~2000 kbps)
    High = 2,
}

impl SimulcastLayer {
    pub const fn rid(self) -> &'static str {
        match self {
            SimulcastLayer::Low => "q",
            SimulcastLayer::Mid => "h",
            SimulcastLayer::High => "f",
        }
    }

    pub const fn target_kbps(self) -> u32 {
        match self {
            SimulcastLayer::Low => 300,
            SimulcastLayer::Mid => 900,
            SimulcastLayer::High => 2000,
        }
    }

    /// Pick the highest layer that fits within `available_kbps`.
    pub const fn for_bandwidth(available_kbps: u32) -> Self {
        if available_kbps >= 2000 {
            SimulcastLayer::High
        } else if available_kbps >= 900 {
            SimulcastLayer::Mid
        } else {
            SimulcastLayer::Low
        }
    }
}

/// Tracks per-subscriber target layers and computes Dynacast active layers for a publisher.
#[derive(Debug, Default)]
pub struct SimulcastRouter {
    /// subscriber_id -> requested layer
    subscribers: HashMap<String, SimulcastLayer>,
}

impl SimulcastRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set or update a subscriber's desired layer (e.g. from UI tile size or BWE).
    pub fn subscribe(&mut self, subscriber_id: impl Into<String>, layer: SimulcastLayer) {
        self.subscribers.insert(subscriber_id.into(), layer);
    }

    /// Remove a subscriber.
    pub fn unsubscribe(&mut self, subscriber_id: &str) {
        self.subscribers.remove(subscriber_id);
    }

    /// Dynacast: returns the exact set of layers that currently have >= 1 subscriber.
    /// Any layer NOT in this set can be paused on the publisher to save uplink bandwidth.
    pub fn active_layers(&self) -> HashSet<SimulcastLayer> {
        self.subscribers.values().copied().collect()
    }

    /// Returns whether a packet of `layer` should be forwarded to `subscriber_id`.
    pub fn should_forward(&self, subscriber_id: &str, layer: SimulcastLayer) -> bool {
        self.subscribers.get(subscriber_id) == Some(&layer)
    }

    /// Estimated total uplink bitrate saved by Dynacast (kbps) compared to always sending all 3 layers.
    pub fn dynacast_saved_kbps(&self) -> u32 {
        let active = self.active_layers();
        let all = SimulcastLayer::Low.target_kbps()
            + SimulcastLayer::Mid.target_kbps()
            + SimulcastLayer::High.target_kbps();
        let used: u32 = active.iter().map(|l| l.target_kbps()).sum();
        all.saturating_sub(used)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulcast_and_dynacast_bandwidth_savings() {
        let mut r = SimulcastRouter::new();
        // 0 subscribers -> Dynacast pauses all 3 layers (saves 3200 kbps)
        assert!(r.active_layers().is_empty());
        assert_eq!(r.dynacast_saved_kbps(), 3200);

        // Two small-tile viewers subscribe to Low (360p) -> High & Mid paused (saves 2900 kbps = 90%)
        r.subscribe("viewer-1", SimulcastLayer::Low);
        r.subscribe("viewer-2", SimulcastLayer::for_bandwidth(500));
        assert_eq!(r.active_layers().len(), 1);
        assert!(r.should_forward("viewer-1", SimulcastLayer::Low));
        assert!(!r.should_forward("viewer-1", SimulcastLayer::High));
        assert_eq!(r.dynacast_saved_kbps(), 2900);

        // One viewer pins speaker to 1080p
        r.subscribe("viewer-1", SimulcastLayer::High);
        assert_eq!(r.active_layers().len(), 2);
        r.unsubscribe("viewer-1");
        r.unsubscribe("viewer-2");
        assert!(r.active_layers().is_empty());
    }
}
