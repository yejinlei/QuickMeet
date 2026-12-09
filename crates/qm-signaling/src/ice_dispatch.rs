//! Multi-instance QuickRelay ICE/TURN load-balanced selector and Ephemeral
//! credential issuer for `qm-signaling`.

use base64::Engine as _;
use ring::hmac;

/// Health & load snapshot of one QuickRelay instance (populated from `/readyz` + `/metrics`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickRelayNode {
    pub instance_id: String,
    pub stun_url: String,
    pub turn_url: String,
    pub active_allocations: u64,
    pub max_allocations: u64,
    pub ready: bool,
}

/// Ephemeral TURN credential compatible with QuickRelay `quickrelay-auth` (`use-auth-secret`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeralTurnCred {
    pub username: String,
    pub credential: String,
    pub expires_at: u64,
}

/// Select up to `count` ready QuickRelay instances with the lowest utilization ratio.
pub fn select_best_nodes(nodes: &[QuickRelayNode], count: usize) -> Vec<QuickRelayNode> {
    let mut candidates: Vec<&QuickRelayNode> = nodes
        .iter()
        .filter(|n| n.ready && (n.max_allocations == 0 || n.active_allocations < n.max_allocations))
        .collect();
    candidates.sort_by(|a, b| {
        let ratio_a = if a.max_allocations == 0 {
            0.0
        } else {
            a.active_allocations as f64 / a.max_allocations as f64
        };
        let ratio_b = if b.max_allocations == 0 {
            0.0
        } else {
            b.active_allocations as f64 / b.max_allocations as f64
        };
        ratio_a
            .partial_cmp(&ratio_b)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    candidates.into_iter().take(count).cloned().collect()
}

/// Issue a WebRTC Ephemeral TURN credential (`<expiry>:<user>` + `base64(HMAC-SHA1(secret, username))`).
pub fn issue_ephemeral_turn_cred(
    user: &str,
    shared_secret: &[u8],
    ttl_secs: u64,
    now_secs: u64,
) -> EphemeralTurnCred {
    let expires_at = now_secs.saturating_add(ttl_secs);
    let username = format!("{expires_at}:{user}");
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, shared_secret);
    let tag = hmac::sign(&key, username.as_bytes());
    let credential = base64::engine::general_purpose::STANDARD.encode(tag.as_ref());
    EphemeralTurnCred {
        username,
        credential,
        expires_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_lowest_load_ready_nodes_and_skips_draining() {
        let nodes = vec![
            QuickRelayNode {
                instance_id: "relay-1".into(),
                stun_url: "stun:192.168.0.10:3478".into(),
                turn_url: "turn:192.168.0.10:3478?transport=udp".into(),
                active_allocations: 4000,
                max_allocations: 5000,
                ready: true,
            },
            QuickRelayNode {
                instance_id: "relay-2".into(),
                stun_url: "stun:192.168.0.11:3478".into(),
                turn_url: "turn:192.168.0.11:3478?transport=udp".into(),
                active_allocations: 100,
                max_allocations: 5000,
                ready: false, // draining / 503
            },
            QuickRelayNode {
                instance_id: "relay-3".into(),
                stun_url: "stun:192.168.0.12:3478".into(),
                turn_url: "turn:192.168.0.12:3478?transport=udp".into(),
                active_allocations: 500,
                max_allocations: 5000,
                ready: true,
            },
        ];
        let picked = select_best_nodes(&nodes, 2);
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[0].instance_id, "relay-3");
        assert_eq!(picked[1].instance_id, "relay-1");
    }

    #[test]
    fn issues_valid_ephemeral_turn_credential() {
        let cred = issue_ephemeral_turn_cred("alice", b"shared-secret", 3600, 1_700_000_000);
        assert_eq!(cred.username, "1700003600:alice");
        assert_eq!(cred.credential.len(), 28);
        assert!(cred.credential.ends_with('='));
    }
}
