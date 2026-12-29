//! The conversation of the household, in memory.

use chrono::{DateTime, TimeDelta, Utc};

use crate::config::HistoryConfig;
use crate::llm::ChatMessage;

/// One completed exchange.
#[derive(Clone, Debug)]
pub struct Turn {
    pub device_id: String,
    pub user_text: String,
    pub reply_text: String,
    pub started_at: DateTime<Utc>,
}

/// One conversation that all devices share.
///
/// A turn takes the messages when it starts, so turns do not wait for each other.
/// It is added only after its reply is complete.
pub struct History {
    window: TimeDelta,
    max_turns: usize,
    turns: Vec<Turn>,
}

impl History {
    pub fn new(config: &HistoryConfig) -> Self {
        Self {
            window: TimeDelta::minutes(config.window_minutes.get().into()),
            max_turns: config.max_turns.get(),
            turns: Vec::new(),
        }
    }

    /// The messages for a new turn: the recent turns and the new text.
    pub fn messages(
        &mut self,
        now: DateTime<Utc>,
        device_id: &str,
        text: &str,
    ) -> Vec<ChatMessage> {
        self.prune(now);
        let mut messages = Vec::new();
        for turn in &self.turns {
            messages.push(ChatMessage::user(&turn.device_id, &turn.user_text));
            messages.push(ChatMessage {
                role: "assistant",
                content: turn.reply_text.clone(),
            });
        }
        messages.push(ChatMessage::user(device_id, text));
        messages
    }

    /// Adds a completed turn.
    pub fn add(&mut self, now: DateTime<Utc>, turn: Turn) {
        self.turns.push(turn);
        self.prune(now);
    }

    fn prune(&mut self, now: DateTime<Utc>) {
        let oldest = now - self.window;
        self.turns.retain(|turn| turn.started_at > oldest);
        let excess = self.turns.len().saturating_sub(self.max_turns);
        self.turns.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No caller can see this, but a server runs for months.
    #[test]
    fn turns_that_no_message_can_use_are_not_kept() {
        let now = "2025-01-01T12:00:00Z".parse().unwrap();
        let mut history = History::new(&HistoryConfig {
            window_minutes: 10.try_into().unwrap(),
            max_turns: 3.try_into().unwrap(),
        });
        for number in 0..100 {
            let turn = Turn {
                device_id: "A".into(),
                user_text: format!("turn {number}"),
                reply_text: "ok".into(),
                started_at: now,
            };
            history.add(now, turn);
        }
        assert_eq!(history.turns.len(), 3);

        history.messages(now + TimeDelta::minutes(30), "B", "now");
        assert_eq!(history.turns.len(), 0);
    }
}
