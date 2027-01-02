//! Settings of the chat, and the API key that they name.

use std::path::Path;
use std::time::Duration;

use hearth_config::{ConfigError, Environment, parse_url};
use serde::{Deserialize, Deserializer, de::Error};
use url::Url;

/// The settings file. `HEARTH_CHAT__*` variables override it.
///
/// This has no `Debug`, because that would show the key.
#[derive(Deserialize)]
pub struct ChatConfig {
    /// The root of an OpenAI-compatible API.
    #[serde(deserialize_with = "http_url")]
    pub base_url: Url,
    pub model: String,
    /// The environment variable that holds the API key.
    api_key_env: Option<String>,
    /// The limit for a connection and for a silence of the model, not for the full reply.
    #[serde(
        rename = "timeout_s",
        default = "default_timeout",
        deserialize_with = "seconds"
    )]
    pub timeout: Duration,
    /// The value of the variable in `api_key_env`.
    #[serde(skip)]
    pub api_key: Option<String>,
}

impl ChatConfig {
    pub fn load(path: &Path, environment: &Environment) -> Result<Self, ConfigError> {
        let mut config: Self = hearth_config::load(path, "HEARTH_CHAT__", environment)?;
        if let Some(name) = &config.api_key_env {
            // The service ignores spaces around the key. With them, the chat would not find
            // the key in an error of the service.
            let key = environment.get(name).map(str::trim);
            let Some(key) = key.filter(|key| !key.is_empty()) else {
                // The setting can hold the key itself by mistake, so do not show it.
                let problem =
                    "api_key_env names a variable that is not set in the environment or .env";
                return Err(ConfigError::invalid(path, problem));
            };
            config.api_key = Some(key.to_owned());
        }
        Ok(config)
    }
}

fn default_timeout() -> Duration {
    Duration::from_secs(30)
}

fn http_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Url, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_url(&text, &["http", "https"])
        .ok_or_else(|| D::Error::custom("must be an http(s) URL with a host"))
}

fn seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let duration = Duration::try_from_secs_f64(f64::deserialize(deserializer)?).ok();
    duration
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| D::Error::custom("must be a finite number above 0"))
}
