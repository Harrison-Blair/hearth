//! Settings of the chat.

use std::path::Path;

use hearth_config::{ConfigError, Environment};
use serde::{Deserialize, Deserializer, de::Error};
use url::Url;

/// The settings file. `HEARTH_CHAT__*` variables override it.
///
/// This has no `Debug`, because that would show the token.
#[derive(Deserialize)]
pub struct ChatConfig {
    /// WebSocket URL of the server.
    #[serde(deserialize_with = "web_socket_url")]
    pub backend_url: String,
    /// The name that `hearth-backend add-device` registered.
    pub device_id: String,
    pub token: String,
}

impl ChatConfig {
    pub fn load(path: &Path, environment: &Environment) -> Result<Self, ConfigError> {
        hearth_config::load(path, "HEARTH_CHAT__", environment)
    }
}

fn web_socket_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let valid = Url::parse(&value).is_ok_and(|url| matches!(url.scheme(), "ws" | "wss"))
        && !value.contains(char::is_whitespace);
    if valid {
        Ok(value)
    } else {
        Err(D::Error::custom("must be a ws(s) URL with a host"))
    }
}
