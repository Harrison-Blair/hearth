//! Settings of the server, and the API keys that they name.

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hearth_config::{ConfigError, Environment, parse_url};
use serde::{Deserialize, Deserializer, de::Error};
use url::Url;

pub const CONFIG_PATH: &str = "config/backend.yaml";

/// The names must also work in `HEARTH_*` variables: small letters, and never `__`.
const NAME_RULE: &str = "[a-z0-9]+([_-][a-z0-9]+)*";

#[derive(Clone, Debug, Deserialize)]
pub struct BackendConfig {
    #[serde(default)]
    pub server: ServerConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub roles: BTreeMap<String, RoleConfig>,
    #[serde(default)]
    pub history: HistoryConfig,
    #[serde(default)]
    pub events: EventsConfig,
    #[serde(default)]
    pub llm: LlmConfig,
    /// The file of these settings, for errors.
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    /// 0 picks a free port.
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            port: 8765,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "ProviderSettings")]
pub enum ProviderConfig {
    /// An OpenAI-compatible API.
    Compatible {
        /// The root of the API.
        base_url: Url,
        /// The environment variable that holds the API key.
        api_key_env: Option<String>,
    },
    /// The ChatGPT plan of the user. Its addresses are not settings, because a wrong one
    /// would send the token to another computer.
    ChatGpt,
}

/// A provider as the file has it.
#[derive(Deserialize)]
struct ProviderSettings {
    r#type: Option<String>,
    #[serde(default, deserialize_with = "http_url")]
    base_url: Option<Url>,
    api_key_env: Option<String>,
}

impl TryFrom<ProviderSettings> for ProviderConfig {
    type Error = &'static str;

    fn try_from(settings: ProviderSettings) -> Result<Self, Self::Error> {
        let ProviderSettings {
            r#type,
            base_url,
            api_key_env,
        } = settings;
        match (r#type.as_deref(), base_url) {
            (None, Some(base_url)) => Ok(Self::Compatible {
                base_url,
                api_key_env,
            }),
            (None, None) => Err("base_url is missing"),
            (Some("chatgpt"), None) if api_key_env.is_none() => Ok(Self::ChatGpt),
            (Some("chatgpt"), _) => Err("type chatgpt has no base_url and no api_key_env"),
            (Some(_), _) => Err("type can only be chatgpt"),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct RoleConfig {
    /// A name from `providers`.
    pub provider: String,
    pub model: String,
    /// How long the model thinks before it answers. Only for a `chatgpt` provider.
    pub reasoning_effort: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub window_minutes: NonZeroU32,
    pub max_turns: NonZeroUsize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            window_minutes: NonZeroU32::new(10).unwrap(),
            max_turns: NonZeroUsize::new(20).unwrap(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct EventsConfig {
    pub dir: PathBuf,
}

impl Default for EventsConfig {
    fn default() -> Self {
        Self {
            dir: "data/events".into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// The limit for a connection and for a silence of the model, not for the full reply.
    #[serde(rename = "timeout_s", deserialize_with = "seconds")]
    pub timeout: Duration,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
        }
    }
}

/// Loads and checks the settings of the server.
pub fn load(path: &Path, environment: &Environment) -> Result<BackendConfig, ConfigError> {
    let mut config: BackendConfig = hearth_config::load(path, "HEARTH_", environment)?;
    config.path = path.to_owned();
    check(&config).map_err(|problem| ConfigError::invalid(path, problem))?;
    Ok(config)
}

impl BackendConfig {
    /// The API key for the provider of a role, or `None` if the provider needs none.
    pub fn api_key<'a>(
        &self,
        role: &str,
        environment: &'a Environment,
    ) -> Result<Option<&'a str>, ConfigError> {
        let provider = &self.providers[&self.roles[role].provider];
        let key = provider.api_key(environment);
        if provider.api_key_env().is_some() && key.is_none() {
            // The setting can hold the key itself by mistake, so do not show it.
            let problem = format!(
                "providers.<name>.api_key_env names a variable that is not set in the \
                 environment or .env; it is the provider of roles.{role}"
            );
            return Err(ConfigError::invalid(&self.path, problem));
        }
        Ok(key)
    }
}

impl ProviderConfig {
    fn api_key_env(&self) -> Option<&str> {
        match self {
            Self::Compatible { api_key_env, .. } => api_key_env.as_deref(),
            Self::ChatGpt => None,
        }
    }

    /// The API key, if the provider has one and its variable is set.
    pub fn api_key<'a>(&self, environment: &'a Environment) -> Option<&'a str> {
        // The provider ignores spaces around the key. With them, the redaction would not
        // find the key in an error of the provider.
        let key = environment.get(self.api_key_env()?)?.trim();
        Some(key).filter(|key| !key.is_empty())
    }
}

/// The errors do not show a name from `providers` or `roles`, except `fast`: a key can
/// stand there by mistake.
fn check(config: &BackendConfig) -> Result<(), String> {
    let providers = config.providers.keys().map(|name| ("providers", name));
    let roles = config.roles.keys().map(|name| ("roles", name));
    for (group, name) in providers.chain(roles) {
        let valid = name.split(['_', '-']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        });
        if !valid {
            return Err(format!("a name in {group} must match {NAME_RULE}"));
        }
    }
    if !config.roles.contains_key("fast") {
        return Err("roles.fast is required".into());
    }
    for (name, role) in &config.roles {
        let name = if name == "fast" { name } else { "<name>" };
        let Some(provider) = config.providers.get(&role.provider) else {
            return Err(format!("roles.{name}.provider is not in providers"));
        };
        if role.reasoning_effort.is_some() && !matches!(provider, ProviderConfig::ChatGpt) {
            return Err(format!(
                "roles.{name}.reasoning_effort needs a provider with type chatgpt"
            ));
        }
    }
    Ok(())
}

fn http_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Url>, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_url(&text, &["http", "https"])
        .map(Some)
        .ok_or_else(|| D::Error::custom("must be an http(s) URL with a host"))
}

fn seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let duration = Duration::try_from_secs_f64(f64::deserialize(deserializer)?).ok();
    duration
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| D::Error::custom("must be a finite number above 0"))
}
