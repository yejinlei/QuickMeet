//! Cross-region SFU Cascade relay routing with loop prevention and max-hop enforcement.

use std::collections::{HashMap, HashSet};

/// Directed RTP cascade link between two regional SFU clusters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeLink {
    pub target_region: String,
    pub target_addr: String,
    pub rtt_ms: u32,
    pub healthy: bool,
}

/// Manages inter-region SFU cascade hops for global low-latency meetings.
#[derive(Debug, Default)]
pub struct CascadeRouter {
    local_region: String,
    max_hops: usize,
    links: HashMap<String, Vec<CascadeLink>>,
}

impl CascadeRouter {
    pub fn new(local_region: impl Into<String>, max_hops: usize) -> Self {
        Self {
            local_region: local_region.into(),
            max_hops: max_hops.max(1),
            links: HashMap::new(),
        }
    }

    pub fn add_link(&mut self, room_id: impl Into<String>, link: CascadeLink) {
        self.links.entry(room_id.into()).or_default().push(link);
    }

    /// Compute next-hop cascade targets for `room_id`, preventing loops via `visited_regions`.
    pub fn next_hops(
        &self,
        room_id: &str,
        visited_regions: &HashSet<String>,
    ) -> Vec<&CascadeLink> {
        if visited_regions.len() >= self.max_hops {
            return Vec::new();
        }
        let Some(list) = self.links.get(room_id) else {
            return Vec::new();
        };
        let mut hops: Vec<&CascadeLink> = list
            .iter()
            .filter(|l| {
                l.healthy
                    && l.target_region != self.local_region
                    && !visited_regions.contains(&l.target_region)
            })
            .collect();
        hops.sort_by_key(|l| l.rtt_ms);
        hops
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_prevents_loops_and_prefers_low_rtt() {
        let mut r = CascadeRouter::new("cn-beijing", 3);
        r.add_link(
            "room-1",
            CascadeLink {
                target_region: "cn-shanghai".into(),
                target_addr: "10.2.0.10:8080".into(),
                rtt_ms: 28,
                healthy: true,
            },
        );
        r.add_link(
            "room-1",
            CascadeLink {
                target_region: "cn-shenzhen".into(),
                target_addr: "10.3.0.10:8080".into(),
                rtt_ms: 42,
                healthy: true,
            },
        );
        r.add_link(
            "room-1",
            CascadeLink {
                target_region: "us-west".into(),
                target_addr: "10.4.0.10:8080".into(),
                rtt_ms: 150,
                healthy: false,
            },
        );

        let mut visited = HashSet::new();
        visited.insert("cn-beijing".to_string());
        let hops = r.next_hops("room-1", &visited);
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0].target_region, "cn-shanghai");

        // Visiting shanghai prevents looping back
        visited.insert("cn-shanghai".to_string());
        let hops2 = r.next_hops("room-1", &visited);
        assert_eq!(hops2.len(), 1);
        assert_eq!(hops2[0].target_region, "cn-shenzhen");
    }
}
