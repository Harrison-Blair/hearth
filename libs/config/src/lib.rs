//! Settings of the hearth programs.
//!
//! A setting comes from the environment, then from `.env`, then from a YAML file.
//! `HEARTH_SERVER__PORT` stands for the setting `server.port` when the prefix is
//! `HEARTH_`. Capital and small letters are the same in these names.

mod dotenv;
mod settings;

use std::path::Path;
use std::{fmt, fs, io};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use serde_saphyr::DuplicateKeyPolicy;
use url::Url;

use settings::{Override, Setting};

/// The settings cannot be loaded or used. The message goes to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError(String);

impl ConfigError {
    /// The message must not contain a key or a token.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// A problem that a program finds in the settings that it loaded from `path`.
    /// Name the setting, but do not show a value that can be secret.
    pub fn invalid(path: &Path, problem: impl fmt::Display) -> Self {
        Self(format!("invalid config {}: {problem}", path.display()))
    }

    fn unreadable(path: &Path, error: io::Error) -> Self {
        Self(format!("cannot read {}: {error}", path.display()))
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// The environment variables of the process and of a `.env` file.
pub struct Environment {
    process: Vec<(String, String)>,
    dotenv: Vec<(String, String)>,
}

impl Environment {
    /// Reads the variables of this process and the file, which can be absent.
    pub fn read(dotenv: &Path) -> Result<Self, ConfigError> {
        let process = std::env::vars_os().map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        });
        Self::with_variables(process, dotenv)
    }

    /// Like [`Environment::read`], with the given variables instead of those of this process.
    pub fn with_variables<N: Into<String>, V: Into<String>>(
        process: impl IntoIterator<Item = (N, V)>,
        dotenv: &Path,
    ) -> Result<Self, ConfigError> {
        let process: Vec<(String, String)> = process
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        let mut variables = Vec::new();
        if dotenv.is_file() {
            let text = fs::read_to_string(dotenv)
                .map_err(|error| ConfigError::unreadable(dotenv, error))?;
            for statement in dotenv::parse(&text) {
                match statement {
                    Ok((name, value)) => {
                        let value = dotenv::interpolate(&value, |name| {
                            last(&variables, name)
                                .or_else(|| last(&process, name))
                                .map(str::to_owned)
                        });
                        variables.push((name, value));
                    }
                    Err(line) => eprintln!(
                        "warning: {}: ignored line {line}, which is not NAME=value",
                        dotenv.display()
                    ),
                }
            }
        }
        Ok(Self {
            process,
            dotenv: variables,
        })
    }

    /// One variable by its exact name, from the process or else from `.env`. An
    /// empty variable counts as absent.
    pub fn get(&self, name: &str) -> Option<&str> {
        [&self.process, &self.dotenv]
            .into_iter()
            .filter_map(|variables| last(variables, name))
            .find(|value| !value.is_empty())
    }

    /// The variables with this prefix as settings, those of the process last.
    fn overrides(&self, prefix: &str) -> Vec<Override> {
        let prefix = prefix.to_lowercase();
        [&self.dotenv, &self.process]
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| {
                let name = name.to_lowercase();
                let path = name.strip_prefix(&prefix)?;
                Some((path.split("__").map(str::to_owned).collect(), value.clone()))
            })
            .collect()
    }
}

fn last<'a>(variables: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = variables.iter().rev().find(|(other, _)| other == name);
    found.map(|(_, value)| value.as_str())
}

/// Reads a URL with one of these schemes and a host.
///
/// The parser repairs `ws:///chat` to `ws://chat`. A forgotten host would send the
/// token or the key to another computer, so this also checks the text itself.
pub fn parse_url(text: &str, schemes: &[&str]) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    let (scheme, rest) = text.split_once("://")?;
    let valid = schemes.contains(&url.scheme())
        && scheme.eq_ignore_ascii_case(url.scheme())
        && !rest.starts_with(['/', '\\'])
        && !text.contains(char::is_whitespace);
    valid.then_some(url)
}

/// Loads the settings of one program.
///
/// `T` must be a struct with serde's `Deserialize`. Its field names are the
/// setting names, and a map in `T` contains groups. An unknown name in the file is
/// an error, also without `deny_unknown_fields`. An error from a `deserialize_with`
/// or `try_from` in `T` gets the file and the setting in front, so its message must
/// not show the value.
pub fn load<T: DeserializeOwned>(
    path: &Path,
    prefix: &str,
    environment: &Environment,
) -> Result<T, ConfigError> {
    if !path.is_file() {
        return Err(ConfigError(format!(
            "config file not found: {}",
            path.display()
        )));
    }
    let yaml = fs::read(path).map_err(|error| ConfigError::unreadable(path, error))?;
    let options = serde_saphyr::options! {
        // Both keep the meaning of existing files.
        duplicate_keys: DuplicateKeyPolicy::LastWins,
        strict_booleans: true,
    };
    let file: Option<Value> =
        serde_saphyr::from_slice_with_options(&yaml, options).map_err(|error| {
            // The message of the library can quote the file, so give only the place.
            let place = error.location().map_or(String::new(), |location| {
                format!(" at line {}, column {}", location.line(), location.column())
            });
            ConfigError(format!("invalid YAML in {}{place}", path.display()))
        })?;
    let file = file.unwrap_or_else(|| Value::Object(Map::new()));
    T::deserialize(Setting::new(file, environment.overrides(prefix)))
        .map_err(|problem| ConfigError::invalid(path, problem))
}
