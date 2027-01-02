//! The conversation, in memory until the chat closes.

use crate::llm::ChatMessage;

/// How many completed turns the model gets with a question.
const MAX_TURNS: usize = 20;

/// The last turns. Each one is a question and its complete reply.
#[derive(Default)]
pub struct History {
    messages: Vec<ChatMessage>,
}

impl History {
    /// The messages for a new question: the last turns and the question.
    pub fn messages(&self, question: &str) -> Vec<ChatMessage> {
        let mut messages = self.messages.clone();
        messages.push(ChatMessage::user(question));
        messages
    }

    /// Adds a completed turn.
    pub fn add(&mut self, question: &str, reply: String) {
        self.messages.push(ChatMessage::user(question));
        self.messages.push(ChatMessage {
            role: "assistant",
            content: reply,
        });
        let excess = self.messages.len().saturating_sub(2 * MAX_TURNS);
        self.messages.drain(..excess);
    }
}
