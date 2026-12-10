//! Meeting history, recording playback index, and permission audit log store.

use std::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingRecord {
    pub room_id: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub peak_participants: usize,
    pub recording_path: Option<String>,
    pub ai_summary_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub timestamp: u64,
    pub room_id: String,
    pub actor: String,
    pub action: String,
}

#[derive(Debug, Default)]
pub struct MeetingAuditStore {
    records: RwLock<Vec<MeetingRecord>>,
    events: RwLock<Vec<AuditEvent>>,
}

impl MeetingAuditStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_meeting(&self, rec: MeetingRecord) {
        self.records.write().unwrap().push(rec);
    }

    pub fn log_event(
        &self,
        timestamp: u64,
        room_id: impl Into<String>,
        actor: impl Into<String>,
        action: impl Into<String>,
    ) {
        self.events.write().unwrap().push(AuditEvent {
            timestamp,
            room_id: room_id.into(),
            actor: actor.into(),
            action: action.into(),
        });
    }

    pub fn list_records(&self) -> Vec<MeetingRecord> {
        self.records.read().unwrap().clone()
    }

    pub fn list_events(&self, room_id: &str) -> Vec<AuditEvent> {
        self.events
            .read()
            .unwrap()
            .iter()
            .filter(|e| e.room_id == room_id)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_meeting_history_and_audit_events() {
        let store = MeetingAuditStore::new();
        store.record_meeting(MeetingRecord {
            room_id: "r-100".into(),
            started_at: 1000,
            ended_at: Some(4600),
            peak_participants: 18,
            recording_path: Some("./data/meetings/r-100.mp4".into()),
            ai_summary_ready: true,
        });
        store.log_event(1005, "r-100", "host", "admit_waiting_room");
        assert_eq!(store.list_records().len(), 1);
        assert_eq!(store.list_events("r-100").len(), 1);
    }
}
