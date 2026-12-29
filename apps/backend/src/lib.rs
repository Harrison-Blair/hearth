//! The hearth server: it signs in devices over WebSocket and streams the replies
//! of a language model to them.

pub mod chatgpt;
pub mod config;
pub mod devices;
pub mod events;
pub mod history;
pub mod llm;
pub mod redaction;
pub mod server;
