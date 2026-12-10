//! SIP / PSTN telephone dial-in gateway state machine (Jitsi Jigasi equivalent).
//!
//! Routes incoming SIP INVITE calls by meeting PIN into a QuickMeet room and
//! maps RFC 4733 DTMF tones (`*6` mute toggle, `*9` raise hand) to room actions.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SipCallState {
    Trying,
    Ringing,
    Established,
    Terminated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtmfCommand {
    ToggleMute,
    ToggleRaiseHand,
}

#[derive(Debug, Clone)]
pub struct SipCall {
    pub call_id: String,
    pub caller_uri: String,
    pub room_id: String,
    pub state: SipCallState,
    pub muted: bool,
    pub hand_raised: bool,
}

#[derive(Debug, Default)]
pub struct SipBridge {
    /// meeting_pin -> room_id
    pin_to_room: HashMap<String, String>,
    calls: HashMap<String, SipCall>,
}

impl SipBridge {
    pub fn register_room_pin(&mut self, pin: impl Into<String>, room_id: impl Into<String>) {
        self.pin_to_room.insert(pin.into(), room_id.into());
    }

    /// Handle incoming SIP INVITE with a dialed meeting PIN.
    pub fn on_invite(
        &mut self,
        call_id: impl Into<String>,
        caller_uri: impl Into<String>,
        pin: &str,
    ) -> Result<&SipCall, &'static str> {
        let room_id = self
            .pin_to_room
            .get(pin)
            .cloned()
            .ok_or("404 Not Found: unknown meeting PIN")?;
        let cid = call_id.into();
        let call = SipCall {
            call_id: cid.clone(),
            caller_uri: caller_uri.into(),
            room_id,
            state: SipCallState::Established,
            muted: false,
            hand_raised: false,
        };
        self.calls.insert(cid.clone(), call);
        Ok(self.calls.get(&cid).unwrap())
    }

    /// Map a DTMF sequence (e.g. `"*6"` = mute, `"*9"` = raise hand) to a room command.
    pub fn on_dtmf(&mut self, call_id: &str, digits: &str) -> Result<DtmfCommand, &'static str> {
        let call = self.calls.get_mut(call_id).ok_or("call not found")?;
        if call.state != SipCallState::Established {
            return Err("call not established");
        }
        match digits {
            "*6" => {
                call.muted = !call.muted;
                Ok(DtmfCommand::ToggleMute)
            }
            "*9" => {
                call.hand_raised = !call.hand_raised;
                Ok(DtmfCommand::ToggleRaiseHand)
            }
            _ => Err("unsupported DTMF sequence"),
        }
    }

    /// Handle SIP BYE and terminate the bridged call.
    pub fn on_bye(&mut self, call_id: &str) -> bool {
        if let Some(c) = self.calls.get_mut(call_id) {
            c.state = SipCallState::Terminated;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sip_dial_in_pin_dtmf_and_bye() {
        let mut bridge = SipBridge::default();
        bridge.register_room_pin("8848", "exec-room");

        assert!(bridge.on_invite("c-bad", "sip:1001@pbx", "0000").is_err());
        let c = bridge.on_invite("c-1", "sip:1001@pbx", "8848").unwrap();
        assert_eq!(c.room_id, "exec-room");
        assert_eq!(c.state, SipCallState::Established);

        assert_eq!(bridge.on_dtmf("c-1", "*6"), Ok(DtmfCommand::ToggleMute));
        assert_eq!(bridge.on_dtmf("c-1", "*9"), Ok(DtmfCommand::ToggleRaiseHand));
        assert!(bridge.on_bye("c-1"));
        assert!(bridge.on_dtmf("c-1", "*6").is_err());
    }
}
