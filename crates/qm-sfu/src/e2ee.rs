//! End-to-End Encryption (E2EE / WebRTC Insertable Streams) metadata & key ratchet.
//!
//! The SFU never decrypts media payloads; it only validates the E2EE frame trailer
//! (key_id + IV length) and forwards opaque ciphertext frames.

/// Magic trailer tag identifying an E2EE-encrypted frame.
pub const E2EE_TRAILER_MAGIC: u8 = 0xE2;

/// Room-level E2EE key epoch metadata (actual key material stays on client endpoints).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct E2eeKeyEpoch {
    pub key_id: u8,
    pub ratchet_generation: u32,
}

impl E2eeKeyEpoch {
    pub const fn new(key_id: u8) -> Self {
        Self {
            key_id,
            ratchet_generation: 0,
        }
    }

    /// Advance the ratchet generation (e.g. when a participant leaves the room).
    pub fn ratchet(&mut self) {
        self.ratchet_generation = self.ratchet_generation.wrapping_add(1);
        self.key_id = self.key_id.wrapping_add(1);
    }
}

/// Inspect an opaque E2EE frame trailer (`[...ciphertext, iv_len, key_id, 0xE2]`).
/// Returns `Some((key_id, iv_len))` if valid, without touching or decrypting the ciphertext.
pub fn inspect_e2ee_frame(frame: &[u8]) -> Option<(u8, u8)> {
    if frame.len() < 4 {
        return None;
    }
    let n = frame.len();
    if frame[n - 1] != E2EE_TRAILER_MAGIC {
        return None;
    }
    let key_id = frame[n - 2];
    let iv_len = frame[n - 3];
    if iv_len == 0 || (iv_len as usize) + 3 >= n {
        return None;
    }
    Some((key_id, iv_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2ee_ratchet_and_frame_inspection() {
        let mut epoch = E2eeKeyEpoch::new(1);
        epoch.ratchet();
        assert_eq!(epoch.key_id, 2);
        assert_eq!(epoch.ratchet_generation, 1);

        // Simulated opaque encrypted frame: 16B ciphertext + 12B IV + iv_len(12) + key_id(2) + magic(0xE2)
        let mut frame = vec![0xAA; 28];
        frame.push(12);
        frame.push(2);
        frame.push(E2EE_TRAILER_MAGIC);
        assert_eq!(inspect_e2ee_frame(&frame), Some((2, 12)));
        assert_eq!(inspect_e2ee_frame(&[1, 2, 3]), None);
    }
}
