//! Real-time meeting room collaboration: Chat, Raise-Hand Queue, and Polls.

use std::collections::{HashMap, HashSet, VecDeque};

const MAX_CHAT_HISTORY: usize = 500;

/// A chat message (broadcast if `to` is `None`, or private DM if `Some`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: u64,
    pub sender: String,
    pub to: Option<String>,
    pub text: String,
    pub timestamp: u64,
}

/// Bounded ring-buffer chat history per room.
#[derive(Debug, Default)]
pub struct ChatHistory {
    next_id: u64,
    messages: VecDeque<ChatMessage>,
}

impl ChatHistory {
    pub fn push(
        &mut self,
        sender: impl Into<String>,
        to: Option<String>,
        text: impl Into<String>,
        timestamp: u64,
    ) -> ChatMessage {
        self.next_id += 1;
        let msg = ChatMessage {
            id: self.next_id,
            sender: sender.into(),
            to,
            text: text.into(),
            timestamp,
        };
        if self.messages.len() >= MAX_CHAT_HISTORY {
            self.messages.pop_front();
        }
        self.messages.push_back(msg.clone());
        msg
    }

    pub fn recent(&self, limit: usize) -> Vec<ChatMessage> {
        self.messages.iter().rev().take(limit).cloned().rev().collect()
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// Ordered raise-hand queue per room (FIFO by timestamp).
#[derive(Debug, Default)]
pub struct RaiseHandQueue {
    /// (user_id, raised_at_secs)
    queue: Vec<(String, u64)>,
}

impl RaiseHandQueue {
    pub fn raise(&mut self, user_id: impl Into<String>, now_secs: u64) -> bool {
        let uid = user_id.into();
        if self.queue.iter().any(|(u, _)| u == &uid) {
            return false;
        }
        self.queue.push((uid, now_secs));
        true
    }

    pub fn lower(&mut self, user_id: &str) -> bool {
        let before = self.queue.len();
        self.queue.retain(|(u, _)| u != user_id);
        self.queue.len() != before
    }

    pub fn list(&self) -> &[(String, u64)] {
        &self.queue
    }
}

/// A live room poll supporting single or multi-choice voting with duplicate protection.
#[derive(Debug, Clone)]
pub struct Poll {
    pub id: u64,
    pub question: String,
    pub options: Vec<String>,
    pub closed: bool,
    /// option_index -> set of voter user_ids
    votes: HashMap<usize, HashSet<String>>,
    /// all voters (for single-choice enforcement)
    voters: HashSet<String>,
}

impl Poll {
    pub fn tally(&self) -> Vec<usize> {
        (0..self.options.len())
            .map(|i| self.votes.get(&i).map(|s| s.len()).unwrap_or(0))
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct PollManager {
    next_id: u64,
    polls: HashMap<u64, Poll>,
}

impl PollManager {
    pub fn create(&mut self, question: impl Into<String>, options: Vec<String>) -> Result<u64, &'static str> {
        if options.len() < 2 {
            return Err("poll requires at least 2 options");
        }
        self.next_id += 1;
        let id = self.next_id;
        self.polls.insert(
            id,
            Poll {
                id,
                question: question.into(),
                options,
                closed: false,
                votes: HashMap::new(),
                voters: HashSet::new(),
            },
        );
        Ok(id)
    }

    pub fn vote(&mut self, poll_id: u64, voter: &str, option_idx: usize) -> Result<(), &'static str> {
        let poll = self.polls.get_mut(&poll_id).ok_or("poll not found")?;
        if poll.closed {
            return Err("poll is closed");
        }
        if option_idx >= poll.options.len() {
            return Err("invalid option index");
        }
        if !poll.voters.insert(voter.to_owned()) {
            return Err("user already voted");
        }
        poll.votes
            .entry(option_idx)
            .or_default()
            .insert(voter.to_owned());
        Ok(())
    }

    pub fn close(&mut self, poll_id: u64) -> Option<Vec<usize>> {
        let poll = self.polls.get_mut(&poll_id)?;
        poll.closed = true;
        Some(poll.tally())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_ring_buffer_raise_hand_and_poll_tally() {
        let mut chat = ChatHistory::default();
        for i in 0..510u64 {
            chat.push("alice", None, format!("msg-{i}"), i);
        }
        assert_eq!(chat.len(), MAX_CHAT_HISTORY);
        assert_eq!(chat.recent(1)[0].text, "msg-509");

        let mut hands = RaiseHandQueue::default();
        assert!(hands.raise("bob", 10));
        assert!(!hands.raise("bob", 11));
        assert!(hands.raise("carol", 12));
        assert_eq!(hands.list().len(), 2);
        assert!(hands.lower("bob"));
        assert_eq!(hands.list()[0].0, "carol");

        let mut polls = PollManager::default();
        let pid = polls
            .create("是否采用 QuickRelay?", vec!["同意".into(), "反对".into()])
            .unwrap();
        polls.vote(pid, "alice", 0).unwrap();
        assert!(polls.vote(pid, "alice", 1).is_err()); // duplicate blocked
        polls.vote(pid, "bob", 0).unwrap();
        let results = polls.close(pid).unwrap();
        assert_eq!(results, vec![2, 0]);
        assert!(polls.vote(pid, "carol", 1).is_err()); // closed
    }
}
