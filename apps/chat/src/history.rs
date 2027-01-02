//! The conversation, in memory until `/clear` or the end of the chat.

use crate::llm::{Answer, ChatMessage};

const NO_ROOM: &str = "The model had no room for the full reply. \
                       Enter /clear to start a new conversation.";
const PART_DROPPED: &str = "The conversation is too long for the model. \
                            It no longer knows the oldest part. \
                            Enter /clear to start a new one.";

/// All completed turns. Each one is a question and its reply.
#[derive(Default)]
pub struct History {
    messages: Vec<ChatMessage>,
    /// The highest number of tokens that the service counted in a request.
    prompt_tokens: Option<u64>,
}

impl History {
    /// The messages for a new question: all turns and the question.
    pub fn messages(&self, question: &str) -> Vec<ChatMessage> {
        let mut messages = self.messages.clone();
        messages.push(ChatMessage::user(question));
        messages
    }

    /// Adds a completed turn. The result is a note for USER if the conversation has
    /// become too long for the model.
    pub fn add(&mut self, question: &str, answer: Answer) -> Option<&'static str> {
        if answer.is_cut && answer.text.is_empty() {
            return Some(NO_ROOM);
        }
        self.messages.push(ChatMessage::user(question));
        self.messages.push(ChatMessage {
            role: "assistant",
            content: answer.text,
        });
        // Each request contains the one before it, so a complete one has more tokens. A long
        // question can hide a loss, because the count still grows. Ollama tells no more.
        let part_dropped =
            answer.prompt_tokens.is_some() && answer.prompt_tokens <= self.prompt_tokens;
        self.prompt_tokens = self.prompt_tokens.max(answer.prompt_tokens);
        if answer.is_cut {
            Some(NO_ROOM)
        } else {
            part_dropped.then_some(PART_DROPPED)
        }
    }
}
