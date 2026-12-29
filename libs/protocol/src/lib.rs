//! WebSocket messages between hearth clients and the backend.
//!
//! Every frame is one JSON object with a `type` field. A client sends only a
//! [`ClientMessage`], the backend only a [`ServerMessage`]. Nothing else may
//! cross the wire.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: i64 = 1;

/// Close code for a wrong protocol version or a malformed or unexpected first message.
pub const CLOSE_BAD_MESSAGE: u16 = 4400;
/// Close code for an unknown device or a wrong token.
pub const CLOSE_UNAUTHORIZED: u16 = 4401;

/// Reason with [`CLOSE_BAD_MESSAGE`] when the first message is not a valid hello.
pub const REASON_EXPECTED_HELLO: &str = "expected hello";
/// Reason with [`CLOSE_BAD_MESSAGE`] when the hello names another protocol version.
pub const REASON_UNSUPPORTED_VERSION: &str = "unsupported protocol version";
/// Reason with [`CLOSE_UNAUTHORIZED`].
pub const REASON_AUTHENTICATION_FAILED: &str = "authentication failed";

/// A message from a client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    Hello {
        device_id: String,
        token: String,
        protocol_version: i64,
    },
    UserText {
        turn_id: String,
        text: String,
    },
}

/// A message from the backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerMessage {
    ReplyDelta {
        turn_id: String,
        text: String,
    },
    ReplyDone {
        turn_id: String,
    },
    Error {
        /// `null` when the error belongs to no turn. The field must be present.
        #[serde(deserialize_with = "present")]
        turn_id: Option<String>,
        code: String,
        message: String,
    },
}

impl ClientMessage {
    /// The JSON text of one frame.
    pub fn encode(&self) -> String {
        encode(self)
    }

    /// Reads the content of a text or binary frame.
    pub fn decode(frame: impl AsRef<[u8]>) -> Result<Self, DecodeError> {
        decode(frame.as_ref())
    }
}

impl ServerMessage {
    /// The JSON text of one frame.
    pub fn encode(&self) -> String {
        encode(self)
    }

    /// Reads the content of a text or binary frame.
    pub fn decode(frame: impl AsRef<[u8]>) -> Result<Self, DecodeError> {
        decode(frame.as_ref())
    }
}

/// A frame that is not a valid message. It holds no detail, because a frame can
/// contain a device token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed message")
    }
}

impl std::error::Error for DecodeError {}

fn encode(message: &impl Serialize) -> String {
    serde_json::to_string(message).expect("a message has only string keys and plain values")
}

fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, DecodeError> {
    // The derived code would also accept a JSON array, so take an object first.
    let fields: Map<String, Value> = serde_json::from_slice(frame).map_err(|_| DecodeError)?;
    T::deserialize(Value::Object(fields)).map_err(|_| DecodeError)
}

/// Without this, serde reads a missing `Option` field as `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}
